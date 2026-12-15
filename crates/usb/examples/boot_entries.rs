//! Lists the boot entries a running m1n1 proxy sees, with each entry's
//! problems and m1n1's own error (development probe; reads only).
//!   cargo run -p orchard-usb --example boot_entries
use orchard_usb::{boot_manager::BootManager, m1n1::Proxy, Mode};

fn main() {
    let devices = orchard_usb::list().expect("listing USB devices");
    let Some(device) = devices.iter().find(|d| d.mode == Mode::M1n1) else {
        eprintln!("no m1n1 proxy attached");
        std::process::exit(1);
    };
    let proxy = Proxy::open(device).expect("opening the proxy");
    let mut manager = BootManager::new(proxy).expect("boot manager");
    match manager.storage_init() {
        Ok(()) => println!("storage: up"),
        Err(e) => println!("storage: {e}"),
    }
    match manager.entries() {
        Ok(entries) => {
            println!("{} entries", entries.len());
            for e in entries {
                println!("entry {}", e.id);
                for (k, v) in &e.keys {
                    println!("  {k} = {v}");
                }
                for p in &e.problems {
                    println!("  PROBLEM {p}");
                }
            }
        }
        Err(e) => println!("entries: {e}"),
    }
}
