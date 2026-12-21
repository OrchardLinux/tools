//! Measures a Samsung firmware once, for its recipe: the archive's members,
//! the modem package's files, one pass over the AP package (kept in WORKDIR,
//! it holds the package's own bytes: keep it local), then each PATH of the
//! system image: a `dir/` is listed, a file measured (size, sha256, place).
//!
//! `samsung_measure MODEL REGION VERSION WORKDIR [PATH…]`
use orchard_boards::data::archive::Archive;
use orchard_boards::data::samsung::FusFile;
use orchard_boards::data::samsung_member::{self as member, Cached, Pass, Ranges};
use orchard_cache::source::{Slice, Source};
use orchard_cache::store::Store;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let work = Path::new(&a[4]);
    let store = Store::open(None).unwrap();
    let file = FusFile::measure(&store, &a[1], &a[2], &a[3], Duration::from_secs(30)).unwrap();
    println!("file {} size {}", file.name(), file.size());
    let mut archive = Archive::open(file).unwrap();
    let names: Vec<_> = archive.entries().map(|e| e.name.clone()).collect();
    for e in archive.entries() {
        println!(
            "member {} method {:?} compressed {} size {}",
            e.name, e.method, e.compressed_size, e.size
        );
    }
    let cp = names.iter().find(|n| n.starts_with("CP_")).unwrap().clone();
    let ap = names.iter().find(|n| n.starts_with("AP_")).unwrap().clone();
    let list = work.join("cp-list.txt");
    if !list.exists() {
        let (entry, start) = archive.member(&cp).unwrap();
        let source = archive.source();
        let input = Ranges::new(source, start, start + entry.compressed_size, 4 << 20);
        let members = member::list(input).unwrap();
        let text: String = members.iter().map(|(k, v)| format!("{k} {v}\n")).collect();
        std::fs::write(&list, &text).unwrap();
    }
    print!("CP:\n{}", std::fs::read_to_string(&list).unwrap());
    let (entry, start) = archive.member(&ap).unwrap();
    let saved = work.join("ap.pass");
    let pass = if saved.exists() {
        Pass::load(&std::fs::read(&saved).unwrap()).unwrap()
    } else {
        let source = archive.source();
        let stream = source.stream(start).unwrap().take(entry.compressed_size);
        let mut next = 0u64;
        let t = std::time::Instant::now();
        let pass = member::pass(stream, "system.img.ext4", &mut |out| {
            if out >= next {
                eprintln!("{} MB out, {:?}", out >> 20, t.elapsed());
                next += 256 << 20;
            }
        })
        .unwrap();
        std::fs::write(&saved, pass.save()).unwrap();
        pass
    };
    println!("AP out {} blocks {}", pass.out, pass.blocks.len());
    for m in &pass.members {
        println!("AP member {} at {} size {}", m.path, m.offset, m.size);
    }
    let mut ap_bytes = Cached::new(
        Slice::new(archive.source(), start, entry.compressed_size).unwrap(),
        256,
    );
    for path in &a[5..] {
        if let Some(dir) = path.strip_suffix('/') {
            match member::list_dir(&mut ap_bytes, &pass, dir) {
                Ok(list) => {
                    for (n, s) in list {
                        println!("{dir}/{n} {s}");
                    }
                }
                Err(e) => println!("{dir}: {e:?}"),
            }
            continue;
        }
        match member::measure(&mut ap_bytes, &pass, path) {
            Ok(m) => println!(
                "MEASURED {} size {} sha256 {} bit {} out {} ranges {:?} compressed {}",
                m.path, m.size, m.sha256, m.place.bit, m.place.out, m.place.ranges, m.compressed
            ),
            Err(e) => println!("{path}: {e:?}"),
        }
    }
}
