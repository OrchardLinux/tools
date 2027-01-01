//! A 32-bit board's restore system as `orchard resize` sends it, without a
//! device: the restore ramdisk with the program in it, the device tree and
//! the restore kernel, each an unencrypted IMG3 file, written to a folder
//! (`ORCHARD_ARM_RAMDISK_DIR` takes such a folder). Fetches what the cache
//! lacks.
//! `restore32 DATA_DIR BOARD PROGRAM TOKEN OUT_DIR`
use orchard_boards::boot_firmware::Plan;
use orchard_boards::catalog::Catalog;
use orchard_cache::store::Store;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, data, board, program, token, out] = &args[..] else {
        eprintln!("usage: restore32 DATA_DIR BOARD PROGRAM TOKEN OUT_DIR");
        std::process::exit(2);
    };
    let catalog = Catalog::open(std::path::Path::new(data)).unwrap();
    let board = catalog.board(board).unwrap();
    let store = Store::open(None).unwrap();
    let plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
    let made = plan.img3_restore(&board, &store, None, &std::fs::read(program).unwrap(), token).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    std::fs::create_dir_all(out).unwrap();
    for (name, bytes) in [("ramdisk.img3", &made.ramdisk), ("devicetree.img3", &made.devicetree), ("kernelcache.img3", &made.kernel)] {
        std::fs::write(std::path::Path::new(out).join(name), bytes).unwrap();
        println!("{name}: {} bytes", bytes.len());
    }
}
