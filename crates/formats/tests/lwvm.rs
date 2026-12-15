//! LwVM against orchard's Python (`lwvm.py`): the headers in `tests/data`
//! are its tests' synthetic ones, and `lwvm.json` holds what it answers for
//! them (parse, free space, a new Linux entry).
use orchard_formats::lwvm::{self, Snapshot};
use serde_json::{json, Value};

const FULL: &[u8] = include_bytes!("data/lwvm-full.bin");
const SHRUNK: &[u8] = include_bytes!("data/lwvm-shrunk.bin");
const ALLOCATED: &[u8] = include_bytes!("data/lwvm-allocated.bin");
const LINUX_ID: &str = "44444444-5555-4666-8777-888888888888";
const BOOT_ID: &str = "b0070000-2222-4333-8444-555555555555";

fn seal(header: &mut [u8]) {
    let sum = lwvm::checksum(header);
    header[0x2c..0x30].copy_from_slice(&sum.to_le_bytes());
}

fn set_word(header: &mut [u8], physical: u64, value: u16) {
    let at = 0x800 + physical as usize * 2;
    header[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn allocated_linux(chunks: u64) -> (Vec<u8>, lwvm::Partition) {
    lwvm::allocate_free(SHRUNK, SHRUNK, LINUX_ID, 601, chunks).unwrap()
}

fn expected() -> Value {
    serde_json::from_str(include_str!("data/lwvm.json")).unwrap()
}

fn partition(p: &lwvm::Partition) -> Value {
    json!({
        "number": p.number, "type": p.kind, "partuuid": p.partuuid, "begin": p.begin, "end": p.end,
        "bytes": p.bytes, "attributes": p.attributes, "name": p.name,
        "extents": p.extents.iter().map(|e| json!({"logical": e.logical, "physical": e.physical, "bytes": e.bytes})).collect::<Vec<_>>(),
    })
}

fn snapshot(s: &Snapshot) -> Value {
    json!({
        "media_bytes": s.media_bytes, "chunk_bytes": s.chunk_bytes, "backup_offset": s.backup_offset,
        "partitions": s.partitions.iter().map(partition).collect::<Vec<_>>(),
    })
}

fn pairs(runs: &[(u64, u64)]) -> Value {
    json!(runs.iter().map(|&(a, b)| json!([a, b])).collect::<Vec<_>>())
}

#[test]
fn headers_read_as_python_reads_them() {
    for (name, header) in [("full", FULL), ("shrunk", SHRUNK)] {
        let want = &expected()[name];
        let read = lwvm::parse(header, header, want["media_bytes"].as_u64()).unwrap();
        let mut theirs = want["snapshot"].clone();
        // Python also records the header's hash, which is not part of the reading.
        theirs.as_object_mut().unwrap().remove("header_sha256");
        assert_eq!(snapshot(&read), theirs, "{name}");
        assert_eq!(pairs(&lwvm::free_runs(header, &read)), want["free_runs"], "{name}");
        // Python gave a new entry the virtual space up to the media's end; iOS
        // allows eight chunks less (lwvm::virtual_end), so the room and the
        // free space part from Python's: none left on the full medium, 345
        // chunks rather than 352 on the shrunk one.
        let (begin, room) = lwvm::virtual_room(&read);
        assert_eq!(begin, want["virtual_room"][0].as_u64().unwrap(), "{name}");
        let ios_room = lwvm::virtual_end(&read).saturating_sub(begin);
        assert_eq!(room, ios_room, "{name}");
        let free_space = pairs(&lwvm::free_space(header, &read));
        match name {
            "full" => assert_eq!((room, free_space), (0, json!([])), "{name}"),
            _ => assert_eq!((room / read.chunk_bytes, free_space), (345, json!([[601, 345]])), "{name}"),
        }
    }
}

#[test]
fn a_new_linux_entry_is_the_header_python_writes_within_ios_room() {
    let want = &expected()["allocate"];
    let (uuid, first) = (want["uuid"].as_str().unwrap(), want["first"].as_u64().unwrap());
    // Python's entry (352 chunks) ends past what iOS allows: iOS would fail
    // the whole header and wait for its root device.
    assert!(lwvm::allocate_free(SHRUNK, SHRUNK, uuid, first, want["chunks"].as_u64().unwrap()).is_err());
    let after = lwvm::parse(ALLOCATED, ALLOCATED, None).unwrap();
    assert!(after.partitions.last().unwrap().end > lwvm::virtual_end(&after));
    // The same entry over the 345 chunks iOS allows: Python's header but for
    // the entry's end, its last seven chunks (free again) and the checksum.
    let (header, made) = lwvm::allocate_free(SHRUNK, SHRUNK, uuid, first, 345).unwrap();
    let mine = lwvm::parse(&header, &header, None).unwrap();
    assert!(mine.partitions.iter().all(|p| p.end <= lwvm::virtual_end(&mine)));
    let mut theirs = want["partition"].clone();
    let chunk = mine.chunk_bytes;
    theirs["end"] = json!(theirs["begin"].as_u64().unwrap() + 345 * chunk);
    theirs["bytes"] = json!(345 * chunk);
    theirs["extents"][0]["bytes"] = json!(345 * chunk);
    assert_eq!(partition(&made), theirs);
    let differ: Vec<usize> = (0..lwvm::HEADER_BYTES).filter(|&i| header[i] != ALLOCATED[i]).collect();
    assert!(differ.iter().all(|&i| (0x2c..0x30).contains(&i) || (0x200 + 2 * 0x80 + 0x28..0x200 + 2 * 0x80 + 0x30).contains(&i) || i >= 0x800));
}

#[test]
fn the_qualified_p105_linux_tail_plans_one_xbootldr_without_touching_ios() {
    let (allocated, linux) = allocated_linux(345);
    let before = lwvm::parse(&allocated, &allocated, Some(64_000_000_000)).unwrap();
    let boot_bytes = 512 << 20;
    let made = lwvm::split_linux_tail(
        &allocated,
        &allocated,
        linux.number,
        BOOT_ID,
        boot_bytes,
        8 << 30,
    )
    .unwrap();
    let repeated = lwvm::split_linux_tail(
        &allocated,
        &allocated,
        linux.number,
        BOOT_ID,
        boot_bytes,
        8 << 30,
    )
    .unwrap();

    assert_eq!(
        made, repeated,
        "the same checked header has one deterministic plan"
    );
    assert_eq!((before.chunk_bytes, made.tail_chunks), (64 << 20, 8));
    assert_eq!(made.source, linux);
    assert_eq!(made.root.bytes, linux.bytes - boot_bytes);
    assert_eq!(made.root.partuuid, linux.partuuid);
    assert_eq!(made.boot.kind, lwvm::XBOOTLDR_TYPE);
    assert_eq!(
        (
            made.boot.partuuid.as_str(),
            made.boot.name.as_str(),
            made.boot.bytes
        ),
        (BOOT_ID, "Boot", boot_bytes)
    );
    assert_eq!(
        made.boot.extents[0].physical,
        made.tail_first_chunk * before.chunk_bytes
    );

    let after = lwvm::parse(&made.header, &made.header, Some(before.media_bytes)).unwrap();
    assert_eq!(
        after.partitions[..2],
        before.partitions[..2],
        "both iOS entries and their chunk ownership stay exact"
    );
    assert_eq!(after.partitions[2], made.root);
    assert_eq!(after.partitions[3], made.boot);

    let source_end = 0x200 + (linux.number - 1) * 0x80 + 40;
    let destination = 0x200 + before.partitions.len() * 0x80;
    let map_start = 0x800 + made.tail_first_chunk as usize * 2;
    let map_end = map_start + made.tail_chunks as usize * 2;
    let changed: Vec<usize> = allocated
        .iter()
        .zip(&made.header)
        .enumerate()
        .filter_map(|(at, (old, new))| (old != new).then_some(at))
        .collect();
    assert!(
        changed.iter().all(|at| {
            (0x28..0x30).contains(at)
                || (source_end..source_end + 8).contains(at)
                || (destination..destination + 0x80).contains(at)
                || (map_start..map_end).contains(at)
        }),
        "changed bytes: {changed:?}"
    );
}

/// A Linux entry iOS grew in three pieces, the 16 GB iPad mini 1's way
/// (docs/bring-up/p105-16gb.md in orchard): its last chunks in LwVM order
/// lie back to back, so the boot partition takes them; the root keeps the
/// rest in order, still scattered, and the kernel shows it on its view disk
/// where it showed the whole entry.
#[test]
fn a_scattered_linux_entry_gives_its_last_chunks_to_the_boot_partition() {
    let (base, linux) = allocated_linux(345);
    let owner = (linux.number - 1) as u16;
    // Logical 0..199 at 601.., 200..299 at 846.., 300..344 at 801...
    let mut pieces = base.clone();
    for physical in 601..946 {
        set_word(&mut pieces, physical, 0xf111);
    }
    for (first, logical, count) in [(601u64, 0u16, 200u16), (846, 200, 100), (801, 300, 45)] {
        for i in 0..count {
            set_word(&mut pieces, first + i as u64, owner << 12 | (logical + i));
        }
    }
    seal(&mut pieces);
    let before = lwvm::parse(&pieces, &pieces, None).unwrap();
    let chunk = before.chunk_bytes;
    assert_eq!(before.partitions[linux.number - 1].extents.len(), 3);
    let place = lwvm::place(&before, linux.number).unwrap();
    assert_eq!(place, lwvm::Place { scattered: true, start: chunk, bytes: 345 * chunk });
    let made = lwvm::split_linux_tail(&pieces, &pieces, linux.number, BOOT_ID, 8 * chunk, 8 << 30).unwrap();
    assert_eq!((made.tail_first_chunk, made.tail_chunks), (838, 8));
    let after = lwvm::parse(&made.header, &made.header, None).unwrap();
    assert_eq!(after.partitions[..2], before.partitions[..2]);
    let root = &after.partitions[linux.number - 1];
    let runs: Vec<(u64, u64)> = root.extents.iter().map(|e| (e.physical / chunk, e.bytes / chunk)).collect();
    assert_eq!(runs, [(601, 200), (846, 100), (801, 37)]);
    assert_eq!(lwvm::place(&after, linux.number).unwrap(), lwvm::Place { scattered: true, start: chunk, bytes: 337 * chunk });
    assert_eq!(lwvm::place(&after, made.boot.number).unwrap(), lwvm::Place { scattered: false, start: 838 * chunk, bytes: 8 * chunk });
    // Only the count, checksum, the root's end, the new descriptor and the
    // eight words that change hands differ: the root's order is kept.
    let changed: Vec<usize> = (0..lwvm::HEADER_BYTES).filter(|&i| pieces[i] != made.header[i]).collect();
    let words = 0x800 + 838 * 2..0x800 + 846 * 2;
    let source_end = 0x200 + (linux.number - 1) * 0x80 + 40;
    let slot = 0x200 + before.partitions.len() * 0x80;
    assert!(changed.iter().all(|at| (0x28..0x30).contains(at) || (source_end..source_end + 8).contains(at) || (slot..slot + 0x80).contains(at) || words.contains(at)), "{changed:?}");
}

#[test]
fn partial_final_root_chunks_survive_every_whole_tail_size() {
    let (base, linux) = allocated_linux(345);
    let snapshot = lwvm::parse(&base, &base, None).unwrap();
    let chunk = snapshot.chunk_bytes;
    let begin = snapshot.partitions[linux.number - 1].begin;
    let end_at = 0x200 + (linux.number - 1) * 0x80 + 40;

    for remainder in [4096, chunk / 2, chunk] {
        let mut allocated = base.clone();
        let bytes = 344 * chunk + remainder;
        allocated[end_at..end_at + 8].copy_from_slice(&(begin + bytes).to_le_bytes());
        seal(&mut allocated);
        for tail_chunks in [1, 2, 8, 16] {
            let made = lwvm::split_linux_tail(
                &allocated,
                &allocated,
                linux.number,
                BOOT_ID,
                tail_chunks * chunk,
                8 << 30,
            )
            .unwrap();
            assert_eq!(made.root.bytes, bytes - tail_chunks * chunk);
            assert_eq!(made.root.bytes % chunk, remainder % chunk);
            assert_eq!(made.boot.bytes, tail_chunks * chunk);
            assert_eq!(made.boot.extents[0].physical, made.tail_first_chunk * chunk);
            assert_eq!(
                lwvm::split_linux_tail(
                    &allocated,
                    &allocated,
                    linux.number,
                    BOOT_ID,
                    tail_chunks * chunk,
                    8 << 30,
                )
                .unwrap(),
                made
            );
        }
    }
}

#[test]
fn unsafe_linux_tail_splits_are_refused_before_a_plan_exists() {
    let (allocated, linux) = allocated_linux(345);
    let snapshot = lwvm::parse(&allocated, &allocated, None).unwrap();
    let chunk = snapshot.chunk_bytes;
    let call = |header: &[u8], number, id, boot, minimum| {
        lwvm::split_linux_tail(header, header, number, id, boot, minimum)
            .map(|_| ())
            .unwrap_err()
            .to_string()
    };

    assert!(
        call(&allocated, 2, BOOT_ID, 8 * chunk, 8 << 30).contains("final"),
        "an iOS entry is never a split source"
    );
    assert!(
        call(SHRUNK, 2, BOOT_ID, 8 * chunk, 8 << 30).contains("unencrypted"),
        "the final iOS Data entry is never a split source"
    );
    assert!(
        call(ALLOCATED, 3, BOOT_ID, 8 * chunk, 8 << 30).contains("iOS's virtual range"),
        "a split never blesses an existing table beyond iOS's limit"
    );
    assert!(call(&allocated, linux.number, BOOT_ID, chunk - 4096, 8 << 30).contains("aligned"));
    assert!(call(&allocated, linux.number, BOOT_ID, 8 * chunk, 1).contains("aligned"));
    assert!(call(&allocated, linux.number, BOOT_ID, 0, 8 << 30).contains("aligned"));
    assert!(call(&allocated, linux.number, BOOT_ID, 8 * chunk, linux.bytes).contains("too little"));
    let huge = u64::MAX / chunk * chunk;
    assert!(call(&allocated, linux.number, BOOT_ID, huge, 8 << 30).contains("larger"));
    assert!(call(&allocated, usize::MAX, BOOT_ID, 8 * chunk, 8 << 30).contains("not found"));
    assert!(call(&allocated, linux.number, "00000000-0000-0000-0000-000000000000", 8 * chunk, 8 << 30).contains("zero"));
    assert!(
        call(
            &allocated,
            linux.number,
            &snapshot.partitions[0].partuuid,
            8 * chunk,
            8 << 30
        )
        .contains("repeated")
    );

    let mut encrypted = allocated.clone();
    let attributes = 0x200 + (linux.number - 1) * 0x80 + 48;
    encrypted[attributes..attributes + 8].copy_from_slice(&1u64.to_le_bytes());
    seal(&mut encrypted);
    assert!(call(&encrypted, linux.number, BOOT_ID, 8 * chunk, 8 << 30).contains("unencrypted"));

    let mut stale_destination = allocated.clone();
    let destination = 0x200 + snapshot.partitions.len() * 0x80;
    stale_destination[destination + 79] = 1;
    seal(&mut stale_destination);
    assert!(
        call(
            &stale_destination,
            linux.number,
            BOOT_ID,
            8 * chunk,
            8 << 30
        )
        .contains("not zero")
    );

    let mut fragmented = allocated.clone();
    let source_owner = (linux.number - 1) as u16;
    set_word(&mut fragmented, 945, 0xf111);
    set_word(&mut fragmented, 946, source_owner << 12 | 344);
    seal(&mut fragmented);
    assert_eq!(
        lwvm::parse(&fragmented, &fragmented, None)
            .unwrap()
            .partitions[linux.number - 1]
            .extents
            .len(),
        2
    );
    // Scattered is no reason to refuse: the boot partition takes the last
    // eight chunks in LwVM order that lie back to back (937..944), and the
    // root keeps logical chunk 344 at 946, now its last.
    let scattered = lwvm::split_linux_tail(&fragmented, &fragmented, linux.number, BOOT_ID, 8 * chunk, 8 << 30).unwrap();
    assert_eq!((scattered.tail_first_chunk, scattered.tail_chunks), (937, 8));
    assert_eq!(scattered.root.extents.len(), 2);
    assert_eq!(scattered.root.extents.last().unwrap().physical, 946 * chunk);
    // Chunks that lie apart everywhere leave no run for it.
    let mut interleaved = allocated.clone();
    for logical in 0..345u16 {
        let physical = if logical % 2 == 0 { 601 + logical as u64 / 2 } else { 945 - logical as u64 / 2 };
        set_word(&mut interleaved, physical, source_owner << 12 | logical);
    }
    seal(&mut interleaved);
    assert!(lwvm::parse(&interleaved, &interleaved, None).is_ok());
    assert!(call(&interleaved, linux.number, BOOT_ID, 8 * chunk, 8 << 30).contains("back to back"));

    let (short, short_linux) = allocated_linux(330);
    let short_snapshot = lwvm::parse(&short, &short, None).unwrap();
    let (not_final, _) = lwvm::allocate(
        &short,
        &short,
        lwvm::XBOOTLDR_TYPE,
        "Existing",
        "b0070000-2222-4333-8444-555555555556",
        931,
        1,
    )
    .unwrap();
    assert_eq!(short_snapshot.partitions.len(), short_linux.number);
    assert!(call(&not_final, short_linux.number, BOOT_ID, 8 * chunk, 8 << 30).contains("final"));

    let mut full = SHRUNK.to_vec();
    for (offset, id) in [
        "30000000-0000-4000-8000-000000000001",
        "30000000-0000-4000-8000-000000000002",
        "30000000-0000-4000-8000-000000000003",
        "30000000-0000-4000-8000-000000000004",
        "30000000-0000-4000-8000-000000000005",
    ]
    .into_iter()
    .enumerate()
    {
        full = lwvm::allocate(&full, &full, lwvm::XBOOTLDR_TYPE, "Held", id, 601 + offset as u64, 1).unwrap().0;
    }
    let (full, final_linux) = lwvm::allocate_free(&full, &full, LINUX_ID, 606, 340).unwrap();
    assert!(call(&full, final_linux.number, BOOT_ID, 8 * chunk, 8 << 30).contains("no destination"));

    let mut overlap = allocated.clone();
    let begin_at = 0x200 + (linux.number - 1) * 0x80 + 32;
    overlap[begin_at..begin_at + 8].copy_from_slice(&snapshot.partitions[1].begin.to_le_bytes());
    seal(&mut overlap);
    assert!(call(&overlap, linux.number, BOOT_ID, 8 * chunk, 8 << 30).contains("overlap"));
}

#[test]
fn what_is_not_a_sound_header_or_free_space_is_refused() {
    let mut torn = FULL.to_vec();
    torn[0x300] ^= 1;
    assert!(lwvm::parse(&torn, &torn, None).is_err(), "a changed header keeps its old checksum");
    assert!(lwvm::parse(FULL, &torn, None).is_err(), "the copies differ");
    assert!(lwvm::parse(FULL, FULL, Some(1 << 20)).is_err(), "another medium size");
    let id = "44444444-5555-4666-8777-888888888888";
    // No free chunk on the full medium; chunk 1 of the shrunk one is taken.
    assert!(lwvm::allocate_free(FULL, FULL, id, 601, 1).is_err());
    assert!(lwvm::allocate_free(SHRUNK, SHRUNK, id, 1, 4).is_err());
    assert!(lwvm::allocate_free(SHRUNK, SHRUNK, id, 601, 353).is_err());
    let taken = lwvm::parse(SHRUNK, SHRUNK, None).unwrap().partitions[0].partuuid.clone();
    assert!(lwvm::allocate_free(SHRUNK, SHRUNK, &taken, 601, 1).is_err());
}
