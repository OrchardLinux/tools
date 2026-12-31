//! LwVM on the iPhone 5 (N42, 16 GB, iOS 8.4.1 12H321). The header here is
//! made up with the phone's geometry: the medium's size, the chunk size, the
//! partitions' virtual ranges and attributes, and a chunk map laid out as the
//! phone's is (Data in two physical runs, six free chunks at the end). Only the
//! identifiers are invented. `ORCHARD_N42_LWVM=FILE` (the first 4 KiB of the
//! phone's `/dev/rdisk0`) checks that it is the phone's layout; the phone's
//! own bytes stay out of the repository.
use orchard_formats::lwvm;

const MEDIA: u64 = 16_000_000_000;
const CHUNK: u64 = 16 << 20;
/// Chunks of the medium, the last one partial and not mapped.
const CHUNKS: u64 = 953;
const SYSTEM: (u64, u64) = (24_576, 2_384_273_408);
const DATA: (u64, u64) = (2_384_273_408, 15_854_493_696);
const SYSTEM_CHUNKS: u64 = 143;
const DATA_CHUNKS: u64 = 803;
/// Data's logical chunks from here on lie before the rest of it, at physical
/// chunk 144 (after System); logical 0 lies at physical 180.
const DATA_WRAP: u64 = 767;
const DATA_ATTRIBUTES: u64 = 0x3_0000_0000_0000;

fn uuid(text: &str) -> [u8; 16] {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
}

fn set_word(header: &mut [u8], physical: u64, word: u16) {
    let at = 0x800 + physical as usize * 2;
    header[at..at + 2].copy_from_slice(&word.to_le_bytes());
}

fn seal(header: &mut [u8]) {
    let sum = lwvm::checksum(header);
    header[0x2c..0x30].copy_from_slice(&sum.to_le_bytes());
}

/// The made-up N42 header: as the phone's, with other identifiers.
fn n42() -> Vec<u8> {
    let mut h = vec![0u8; lwvm::HEADER_BYTES];
    h[..16].copy_from_slice(&lwvm::MAGIC);
    h[0x10..0x20].copy_from_slice(&uuid("11111111-2222-4333-8444-555555555555"));
    h[0x20..0x28].copy_from_slice(&MEDIA.to_le_bytes());
    h[0x28..0x2c].copy_from_slice(&2u32.to_le_bytes());
    let parts = [
        ("System", "aaaaaaaa-0000-4000-8000-000000000001", SYSTEM, 0u64),
        ("Data", "aaaaaaaa-0000-4000-8000-000000000002", DATA, DATA_ATTRIBUTES),
    ];
    for (i, (name, id, (begin, end), attributes)) in parts.into_iter().enumerate() {
        let d = &mut h[0x200 + i * 0x80..0x280 + i * 0x80];
        d[..16].copy_from_slice(&uuid(lwvm::HFS_TYPE));
        d[16..32].copy_from_slice(&uuid(id));
        d[32..40].copy_from_slice(&begin.to_le_bytes());
        d[40..48].copy_from_slice(&end.to_le_bytes());
        d[48..56].copy_from_slice(&attributes.to_le_bytes());
        for (j, unit) in name.encode_utf16().enumerate() {
            d[56 + j * 2..58 + j * 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    for physical in 0..1024u64 {
        let word = match physical {
            0 => 0xf000,
            p if p <= SYSTEM_CHUNKS => (p - 1) as u16,
            p if p < 1 + SYSTEM_CHUNKS + (DATA_CHUNKS - DATA_WRAP) => 0x1000 | (DATA_WRAP + p - 1 - SYSTEM_CHUNKS) as u16,
            p if p < 1 + SYSTEM_CHUNKS + DATA_CHUNKS => 0x1000 | (p - 1 - SYSTEM_CHUNKS - (DATA_CHUNKS - DATA_WRAP)) as u16,
            p if p < CHUNKS => 0xf111,
            _ => 0xf3ff,
        };
        set_word(&mut h, physical, word);
    }
    seal(&mut h);
    h
}

/// What releasing Data's tail leaves (the iOS resize step's job, in
/// shaynelegault/resize-hfs): Data keeps logical chunks `0..keep`, its entry
/// ends `keep` chunks after its start, and its other chunks are free.
fn released(keep: u64) -> Vec<u8> {
    let mut h = n42();
    let end = DATA.0 + keep * CHUNK;
    h[0x280 + 40..0x280 + 48].copy_from_slice(&end.to_le_bytes());
    for physical in 1..CHUNKS {
        let word = u16::from_le_bytes([h[0x800 + physical as usize * 2], h[0x801 + physical as usize * 2]]);
        if word >> 12 == 1 && u64::from(word & 0xfff) >= keep {
            set_word(&mut h, physical, 0xf111);
        }
    }
    seal(&mut h);
    h
}

#[test]
fn the_phones_layout_reads() {
    let h = n42();
    let s = lwvm::parse(&h, &h, Some(MEDIA)).unwrap();
    assert_eq!((s.chunk_bytes, s.backup_offset), (CHUNK, CHUNK - 4096));
    let (system, data) = (&s.partitions[0], &s.partitions[1]);
    assert_eq!((system.name.as_str(), system.bytes, system.extents.len()), ("System", SYSTEM.1 - SYSTEM.0, 1));
    assert_eq!((data.name.as_str(), data.attributes, data.bytes.div_ceil(CHUNK)), ("Data", DATA_ATTRIBUTES, DATA_CHUNKS));
    // Data lies in two pieces, its end before its start: the kernel's LwVM
    // partition reader skips it (only the FTL's volume view shows it).
    assert_eq!(data.extents.len(), 2);
    assert_eq!((data.extents[0].logical, data.extents[0].physical), (0, 180 * CHUNK));
    assert_eq!((data.extents[1].logical, data.extents[1].physical), (DATA_WRAP * CHUNK, 144 * CHUNK));
    // As it comes from iOS: six free chunks at the end, nothing near 8 GiB,
    // and Data ends where iOS lets a partition end (eight chunks short of
    // the media, lwvm::virtual_end): no virtual room for another entry.
    assert_eq!(lwvm::free_runs(&h, &s), vec![(947, 6)]);
    assert_eq!(s.partitions[1].end, lwvm::virtual_end(&s));
    assert_eq!(lwvm::virtual_room(&s).1, 0);
    assert_eq!(lwvm::free_space(&h, &s), vec![]);
}

#[test]
fn a_released_data_tail_leaves_two_runs() {
    // Data cut to 261 chunks (about 4.1 GiB): the logical tail 767..802 frees
    // physical 144..179 (36 chunks, room for the 512 MiB boot partition); the
    // rest frees one run that joins the six free chunks: 512 chunks, 8 GiB.
    let keep = 261;
    let h = released(keep);
    let s = lwvm::parse(&h, &h, Some(MEDIA)).unwrap();
    assert_eq!(s.partitions[1].extents.len(), 1, "what is left of Data lies in one piece");
    assert_eq!(lwvm::free_space(&h, &s), vec![(180 + keep, 512), (144, 36)]);
    // Both Linux entries fit: the boot partition in the small run, the root in
    // the big one up to the virtual space iOS allows: Data gave up 542
    // chunks of it, the boot partition takes 32, and System's range ends
    // partway into a chunk, so the root gets 509 (not 512).
    let (boot, made) = lwvm::allocate(&h, &h, "bc13c2ff-59e6-4262-a352-b275fd6f7172", "Boot", "aaaaaaaa-0000-4000-8000-000000000003", 144, 32).unwrap();
    assert_eq!(made.extents.len(), 1);
    let id = "aaaaaaaa-0000-4000-8000-000000000004";
    let room = lwvm::virtual_room(&lwvm::parse(&boot, &boot, Some(MEDIA)).unwrap()).1 / CHUNK;
    assert_eq!(room, 509);
    assert!(lwvm::allocate_free(&boot, &boot, id, 180 + keep, room + 1).is_err(), "past iOS's limit");
    let (root, made) = lwvm::allocate_free(&boot, &boot, id, 180 + keep, room).unwrap();
    assert_eq!((made.number, made.bytes), (4, room * CHUNK));
    let after = lwvm::parse(&root, &root, Some(MEDIA)).unwrap();
    assert_eq!(after.partitions.len(), 4);
    assert!(after.partitions.iter().all(|p| p.end <= lwvm::virtual_end(&after)));
}

/// The phone's own header, where `ORCHARD_N42_LWVM` names it: the made-up
/// one differs from it only in the identifiers and so in the checksum.
#[test]
fn the_made_up_header_is_the_phones_layout() {
    let Some(path) = std::env::var_os("ORCHARD_N42_LWVM") else {
        eprintln!("ORCHARD_N42_LWVM is not set; the phone's header is not compared");
        return;
    };
    let real = std::fs::read(path).unwrap();
    let real = &real[..lwvm::HEADER_BYTES];
    let theirs = lwvm::parse(real, real, Some(MEDIA)).unwrap();
    let ours = n42();
    let mine = lwvm::parse(&ours, &ours, Some(MEDIA)).unwrap();
    for (a, b) in theirs.partitions.iter().zip(&mine.partitions) {
        assert_eq!((a.number, &a.kind, a.begin, a.end, a.attributes, &a.name, &a.extents), (b.number, &b.kind, b.begin, b.end, b.attributes, &b.name, &b.extents));
    }
    assert_eq!(real[0x20..0x2c], ours[0x20..0x2c], "medium size and entry count");
    assert_eq!(real[0x800..], ours[0x800..], "the chunk map");
    assert_eq!(lwvm::free_space(real, &theirs), lwvm::free_space(&ours, &mine));
}

/// iOS's release of Data's tail after a 3 GiB shrink frees the two runs the
/// N42 install windows are: 144..179 and 372..952.
#[test]
fn releasing_datas_tail_frees_the_install_windows() {
    let h = n42();
    let _one = RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    lwvm::allow_n42_release(Some(&h));
    let released = lwvm::n42_released(&h).expect("the restore's layout is released");
    let s = lwvm::parse(&released, &released, Some(MEDIA)).unwrap();
    let mut runs = lwvm::free_runs(&released, &s);
    runs.sort();
    assert_eq!(runs, vec![(144, 36), (372, 581)]);
    let data = s.partitions.iter().find(|p| p.number == 2).unwrap();
    assert_eq!(data.bytes, lwvm::N42_DATA_RELEASED_BYTES);
    // Already released, or any other table: nothing to release.
    assert!(lwvm::n42_released(&released).is_none());
    // Only Data's end, its freed chunks and the CRC change.
    let changed: Vec<usize> = (0..h.len()).filter(|&i| h[i] != released[i]).collect();
    assert!(changed.iter().all(|&i| (0x2c..0x30).contains(&i) || (0x2a8..0x2b0).contains(&i) || i >= 0x800));
}

/// The iPhone 5 GSM (N41): the same restore leaves its Data ending where the
/// N42's does, but its System is 240 KiB smaller, so Data starts 240 KiB
/// earlier. The release keeps 3 GiB from Data's own start.
#[test]
fn the_n41s_release_keeps_3_gib_from_its_own_start() {
    let begin = DATA.0 - (240 << 10);
    let mut h = n42();
    h[0x200 + 40..0x200 + 48].copy_from_slice(&begin.to_le_bytes());
    h[0x280 + 32..0x280 + 40].copy_from_slice(&begin.to_le_bytes());
    seal(&mut h);
    let s = lwvm::parse(&h, &h, Some(MEDIA)).unwrap();
    assert_eq!((s.partitions[0].end, s.partitions[1].begin, s.partitions[1].end), (begin, begin, DATA.1));
    let _one = RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    lwvm::allow_n42_release(Some(&h));
    let released = lwvm::n42_released(&h).expect("the N41's restore layout is released");
    let s = lwvm::parse(&released, &released, Some(MEDIA)).unwrap();
    let data = s.partitions.iter().find(|p| p.number == 2).unwrap();
    assert_eq!(data.bytes, 3 << 30);
    assert_eq!((data.begin, data.end), (begin, begin + (3 << 30)));
    let mut runs = lwvm::free_runs(&released, &s);
    runs.sort();
    assert_eq!(runs, vec![(144, 36), (372, 581)]);
    assert!(lwvm::n42_released(&released).is_none());
}

/// With `ORCHARD_N42_LWVM` (the phone's first 4 KiB) and
/// `ORCHARD_N42_RELEASED_SHA256` (resize-hfs-n42 `release-plan`'s
/// `expectedLwvmSHA256`): the release is byte for byte iOS's own.
#[test]
fn the_release_is_ioss_own_on_the_phones_table() {
    let (Ok(file), Ok(expected)) = (std::env::var("ORCHARD_N42_LWVM"), std::env::var("ORCHARD_N42_RELEASED_SHA256")) else {
        return;
    };
    let header = std::fs::read(file).unwrap();
    let _one = RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    lwvm::allow_n42_release(Some(&header[..lwvm::HEADER_BYTES]));
    let released = lwvm::n42_released(&header[..lwvm::HEADER_BYTES]).unwrap();
    use sha2::Digest;
    let got: String = sha2::Sha256::digest(&released).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(got, expected);
}

/// The confirmation is one table's: the tests that set it take turns.
static RELEASE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A phone whose iOS confirmed the shrink says nothing about another phone,
/// or about itself after a restore: their tables have GUIDs of their own.
#[test]
fn a_release_is_only_for_the_table_ios_confirmed() {
    let _one = RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    let a = n42();
    let mut b = n42();
    b[0x10] ^= 1; // the medium's GUID
    seal(&mut b);
    lwvm::allow_n42_release(None);
    assert!(lwvm::n42_released(&a).is_none());
    lwvm::allow_n42_release(Some(&a));
    assert!(lwvm::n42_released(&a).is_some());
    assert!(lwvm::n42_released(&b).is_none());
    // Forgotten when the next try starts.
    lwvm::allow_n42_release(None);
    assert!(lwvm::n42_released(&a).is_none());
}
