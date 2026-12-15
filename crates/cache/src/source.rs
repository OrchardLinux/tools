//! Random access to bytes, wherever they live.
use crate::{Code, Context, Error, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Bytes of a known size that can be read at any offset.
pub trait Source {
    fn size(&self) -> u64;

    /// Reads exactly `len` bytes at `offset`. Callers use [`Source::read_at`],
    /// which checks the range first.
    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>>;

    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset
            .checked_add(len as u64)
            .is_none_or(|end| end > self.size())
        {
            return Err(Error::new(Code::Format, "read past the end of the source"));
        }
        let data = self.fetch(offset, len)?;
        if data.len() != len {
            return Err(Error::new(
                Code::Io,
                "source returned the wrong number of bytes",
            ));
        }
        Ok(data)
    }

    /// Several ranges (offset, length), in the order asked. A remote source
    /// fetches them in one round trip where its server can; the others read
    /// them one after another.
    fn read_ranges(&mut self, ranges: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
        ranges
            .iter()
            .map(|&(offset, len)| self.read_at(offset, len))
            .collect()
    }

    /// Another reader of the same bytes that a second thread can use while
    /// this one is busy, where the source can give one: a remote file can
    /// (another connection), so its parts can be fetched side by side.
    fn fork(&self) -> Option<Box<dyn Source + Send>> {
        None
    }
}

impl<S: Source + ?Sized> Source for &mut S {
    fn size(&self) -> u64 {
        (**self).size()
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        (**self).fetch(offset, len)
    }

    fn read_ranges(&mut self, ranges: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
        (**self).read_ranges(ranges)
    }

    fn fork(&self) -> Option<Box<dyn Source + Send>> {
        (**self).fork()
    }
}

impl<S: Source + ?Sized> Source for Box<S> {
    fn size(&self) -> u64 {
        (**self).size()
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        (**self).fetch(offset, len)
    }

    fn read_ranges(&mut self, ranges: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
        (**self).read_ranges(ranges)
    }

    fn fork(&self) -> Option<Box<dyn Source + Send>> {
        (**self).fork()
    }
}

impl Source for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        Ok(self[offset as usize..offset as usize + len].to_vec())
    }
}

/// A local file.
pub struct FileSource {
    file: File,
    size: u64,
}

impl FileSource {
    pub fn open(path: &Path) -> Result<FileSource> {
        let file = File::open(path).context(path.display())?;
        let size = file.metadata().context(path.display())?.len();
        Ok(FileSource { file, size })
    }
}

impl Source for FileSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(offset))?;
        let mut data = vec![0; len];
        self.file.read_exact(&mut data)?;
        Ok(data)
    }
}

/// A window into another source, such as one member of an archive.
pub struct Slice<S> {
    source: S,
    base: u64,
    size: u64,
}

impl<S: Source> Slice<S> {
    pub fn new(source: S, base: u64, size: u64) -> Result<Slice<S>> {
        if base.checked_add(size).is_none_or(|end| end > source.size()) {
            return Err(Error::new(
                Code::Format,
                "slice extends past the end of the source",
            ));
        }
        Ok(Slice { source, base, size })
    }
}

impl<S: Source> Source for Slice<S> {
    fn size(&self) -> u64 {
        self.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.source.read_at(self.base + offset, len)
    }

    fn read_ranges(&mut self, ranges: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
        let mut moved = Vec::with_capacity(ranges.len());
        for &(offset, len) in ranges {
            if offset
                .checked_add(len as u64)
                .is_none_or(|end| end > self.size)
            {
                return Err(Error::new(Code::Format, "read past the end of the source"));
            }
            moved.push((self.base + offset, len));
        }
        self.source.read_ranges(&moved)
    }

    fn fork(&self) -> Option<Box<dyn Source + Send>> {
        let source = self.source.fork()?;
        Some(Box::new(Slice {
            source,
            base: self.base,
            size: self.size,
        }))
    }
}

/// Another source read in whole pages, keeping recent pages in memory: for
/// a file that is read in many small pieces near each other, each of which
/// would otherwise be a request of its own. Missing pages next to each other
/// are fetched in one read.
pub struct Paged<S> {
    source: S,
    page: u64,
    budget: usize,
    pages: HashMap<u64, Vec<u8>>,
    kept: usize,
}

impl<S: Source> Paged<S> {
    /// Pages of `page` bytes, at most `budget` bytes of them kept.
    pub fn new(source: S, page: usize, budget: usize) -> Paged<S> {
        Paged {
            source,
            page: page.max(1) as u64,
            budget,
            pages: HashMap::new(),
            kept: 0,
        }
    }

    /// Fetches pages `first..=last` that are not kept, in runs.
    fn load(&mut self, first: u64, last: u64) -> Result<()> {
        let mut n = first;
        while n <= last {
            if self.pages.contains_key(&n) {
                n += 1;
                continue;
            }
            let run = n;
            while n <= last && !self.pages.contains_key(&n) {
                n += 1;
            }
            let start = run * self.page;
            let end = (n * self.page).min(self.source.size());
            let data = self.source.read_at(start, (end - start) as usize)?;
            if self.kept + data.len() > self.budget {
                // Keep what this read needs: drop the rest.
                self.pages.retain(|&k, _| (first..=last).contains(&k));
                self.kept = self.pages.values().map(Vec::len).sum();
            }
            self.kept += data.len();
            for (i, chunk) in data.chunks(self.page as usize).enumerate() {
                self.pages.insert(run + i as u64, chunk.to_vec());
            }
        }
        Ok(())
    }
}

impl<S: Source> Source for Paged<S> {
    fn size(&self) -> u64 {
        self.source.size()
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let (first, last) = (offset / self.page, (offset + len as u64 - 1) / self.page);
        self.load(first, last)?;
        let mut out = Vec::with_capacity(len);
        for n in first..=last {
            let page = &self.pages[&n];
            let from = offset.saturating_sub(n * self.page) as usize;
            let to = ((offset + len as u64) - n * self.page).min(page.len() as u64) as usize;
            out.extend_from_slice(&page[from..to]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records each read's offset and length.
    struct Logged(Vec<u8>, Vec<(u64, usize)>);

    impl Source for Logged {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
            self.1.push((offset, len));
            self.0.fetch(offset, len)
        }
    }

    #[test]
    fn paged_reads_whole_pages_once() {
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let mut paged = Paged::new(Logged(data.clone(), Vec::new()), 100, 1000);
        assert_eq!(paged.read_at(150, 10).unwrap(), data[150..160]);
        assert_eq!(paged.read_at(120, 70).unwrap(), data[120..190]);
        // Pages 1 and 4 are kept; 2 and 3 are fetched together; the last
        // page is short.
        assert_eq!(paged.read_at(110, 340).unwrap(), data[110..450]);
        assert_eq!(paged.read_at(950, 50).unwrap(), data[950..]);
        assert!(paged.read_at(950, 51).is_err());
        assert_eq!(paged.source.1, [(100, 100), (200, 300), (900, 100)]);
    }

    #[test]
    fn paged_stays_within_its_budget() {
        let data = vec![5u8; 1000];
        let mut paged = Paged::new(Logged(data, Vec::new()), 100, 250);
        for at in [0, 300, 600, 900, 0] {
            assert_eq!(paged.read_at(at, 100).unwrap(), [5; 100]);
            assert!(paged.kept <= 250);
        }
        // Page 0 was dropped to make room, so it is read again.
        assert_eq!(paged.source.1.len(), 5);
    }

    #[test]
    fn slice_stays_inside_its_window() {
        let data: Vec<u8> = (0..100).collect();
        let mut slice = Slice::new(data, 10, 20).unwrap();
        assert_eq!(slice.read_at(5, 3).unwrap(), [15, 16, 17]);
        assert!(slice.read_at(18, 3).is_err());
        assert!(Slice::new(vec![0; 10], 5, 6).is_err());
    }

    #[test]
    fn ranges_pass_through_a_slice() {
        let data: Vec<u8> = (0..100).collect();
        let mut slice = Slice::new(Logged(data, Vec::new()), 10, 20).unwrap();
        assert_eq!(
            slice.read_ranges(&[(0, 2), (18, 2)]).unwrap(),
            [vec![10, 11], vec![28, 29]]
        );
        assert!(slice.read_ranges(&[(0, 2), (19, 2)]).is_err());
        assert_eq!(slice.source.1, [(10, 2), (28, 2)]);
    }
}
