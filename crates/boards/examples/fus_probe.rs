use orchard_boards::data::archive::Archive;
use orchard_boards::data::samsung::FusFile;
use orchard_cache::store::Store;
use std::time::Duration;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let store = Store::open(None).unwrap();
    let file = FusFile::measure(&store, &a[1], &a[2], &a[3], Duration::from_secs(30)).unwrap();
    println!("file {} size {}", file.name(), orchard_cache::source::Source::size(&file));
    let archive = Archive::open(file).unwrap();
    for e in archive.entries() {
        println!("{:?}", e);
    }
}
