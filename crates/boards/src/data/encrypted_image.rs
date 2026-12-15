//! An encrypted disk image read as the image inside it: only the chunks
//! holding what is read are fetched and decrypted.
use orchard_cache::source::Source;
use orchard_cache::Result;
use orchard_formats::encrcdsa::{self, Layout, KEY};

pub struct Encrypted<S> {
    source: S,
    layout: Layout,
    key: [u8; KEY],
}

impl<S: Source> Encrypted<S> {
    pub fn open(mut source: S, key: [u8; KEY]) -> Result<Encrypted<S>> {
        let header = source.read_at(0, encrcdsa::HEADER.min(source.size() as usize))?;
        let layout = Layout::parse(&header, source.size())?;
        Ok(Encrypted {
            source,
            layout,
            key,
        })
    }
}

impl<S: Source> Source for Encrypted<S> {
    fn size(&self) -> u64 {
        self.layout.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let chunk = self.layout.chunk;
        let first = offset / chunk;
        let last = (offset + len as u64).div_ceil(chunk);
        // Chunks next to each other come in one read.
        let mut raw = self.source.read_at(
            self.layout.base + first * chunk,
            ((last - first) * chunk) as usize,
        )?;
        for (number, bytes) in (first..last).zip(raw.chunks_mut(chunk as usize)) {
            encrcdsa::decrypt(&self.key, number, bytes)?;
        }
        let from = (offset - first * chunk) as usize;
        raw.truncate(from + len);
        raw.drain(..from);
        Ok(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_across_chunks_and_stops_at_the_image_size() {
        let key: [u8; KEY] = std::array::from_fn(|i| 200 - i as u8);
        let plain: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8).collect();
        let file = encrcdsa::write(&key, &plain).unwrap();
        let mut image = Encrypted::open(file.clone(), key).unwrap();
        assert_eq!(image.size(), 20_000);
        for (offset, len) in [(0, 1), (4090, 12), (4096, 4096), (100, 19_900), (19_999, 1)] {
            assert_eq!(
                image.read_at(offset, len).unwrap(),
                plain[offset as usize..offset as usize + len]
            );
        }
        assert!(image.read_at(19_999, 2).is_err());
        assert!(Encrypted::open(file[..5000].to_vec(), key).is_err());
        assert!(Encrypted::open(vec![0; 5000], key).is_err());
    }
}
