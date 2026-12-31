//! Reads one IMG3 member of a 32-bit firmware (a restore ramdisk, a
//! kernelcache, a device tree) with its public key, and for a ramdisk says
//! what a program of ours would find in it: the HFS+ volume, the programs
//! the restore system starts, and whether one of them can be replaced.
//!
//! Usage: img3_ramdisk FILE [IV KEY] [--replace PATH PROGRAM] [--out FILE]
//! Nothing is sent anywhere; `--out` writes the unencrypted IMG3 a patched
//! iBEC takes.
use orchard_formats::crypto::{self, Key};
use orchard_formats::hfs::{Listed, Volume};
use orchard_formats::{hfs_edit, img3};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str, n: usize| args.iter().position(|a| a == name).map(|at| args[at + 1..at + 1 + n].to_vec());
    let plain: Vec<&String> = args.iter().take_while(|a| !a.starts_with("--")).collect();
    let bytes = std::fs::read(plain[0]).expect("the IMG3 file");
    let image = img3::Image::parse(&bytes).expect("an IMG3");
    let key = (plain.len() >= 3).then(|| Key { iv: crypto::hex(plain[1]).expect("IV").try_into().expect("16-byte IV"), key: crypto::hex(plain[2]).expect("key") });
    let mut data = image.decode(key.as_ref()).expect("the payload");
    println!("IMG3 type {:?}, encrypted: {}, payload {} bytes", String::from_utf8_lossy(&bytes[16..20].iter().rev().copied().collect::<Vec<_>>()), image.encrypted, data.len());
    println!("payload starts {:02x?}", &data[..16.min(data.len())]);
    if hfs_edit::is_volume(&data) {
        let header = &data[1024..1536];
        let be32 = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
        println!("HFS volume: signature {:?}, block size {}, {} blocks, {} free", String::from_utf8_lossy(&header[..2]), be32(40), be32(44), be32(48));
        let mut volume = Volume::open(&data[..], 0).expect("the volume");
        println!("name {:?}", volume.name().expect("the name"));
        for folder in ["", "sbin", "bin", "usr/local/bin", "usr/libexec", "usr/sbin", "System/Library/LaunchDaemons", "etc"] {
            let Ok(listed) = volume.list(folder) else {
                println!("/{folder}: none");
                continue;
            };
            let names: Vec<String> = listed
                .iter()
                .map(|(name, kind)| match kind {
                    Listed::File => format!("{name} ({})", volume.file_size(&format!("{folder}/{name}").trim_start_matches('/').to_owned()).unwrap_or(0)),
                    Listed::Folder => format!("{name}/"),
                    Listed::Symlink => format!("{name}@"),
                })
                .collect();
            println!("/{folder}: {}", names.join(", "));
        }
        drop(volume);
        if let Some(replace) = flag("--replace", 2) {
            let program = std::fs::read(&replace[1]).expect("the program");
            match hfs_edit::replace(&mut data, &replace[0], &program) {
                Ok(done) => {
                    let back = Volume::open(&data[..], 0).and_then(|mut v| v.read(&replace[0])).expect("reading it back");
                    println!("replaced {}: {done:?}, reads back equal: {}", replace[0], back == program);
                }
                Err(refusal) => println!("NOT replaced {}: {refusal:?}", replace[0]),
            }
        }
    }
    if let Some(out) = flag("--out", 1) {
        std::fs::write(&out[0], image.plain(&data).expect("the unencrypted IMG3")).expect("writing");
        println!("wrote {}", out[0]);
    }
}
