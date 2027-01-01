#!/usr/bin/env python3
"""Runs resize.c's Mac test build against made-up disks: a table like the
one the LwVM driver shows (revision 1, 4096-byte blocks, System and Data),
a Data volume header and an LwVM header. Checks what is written and every
refusal. Usage: test-resize.py PROGRAM"""
import os, struct, subprocess, sys, tempfile, zlib

BLOCK = 4096
CHUNK = 16 << 20  # a 16 GB medium
MEDIA = 15_854_493_696 + (1 << 20)
HFS = bytes.fromhex("005346480000aa11aa1100306543ecac")
LINUX = bytes.fromhex("af3dc60f838472478e793d69d8477de4")
SYSTEM_FIRST, DATA_FIRST, DATA_LAST = 6, 555993, 3870725
BLOCKS = DATA_LAST + 1 + 40


def entry(kind, unique, first, last, attributes, name):
    return kind + unique + struct.pack("<QQQ", first, last, attributes) + name.encode("utf-16-le").ljust(72, b"\0")


def header(current, other, entries_lba, entries, count=4):
    h = bytearray(BLOCK)
    struct.pack_into("<8sIIIIQQQQ16sQIII", h, 0, b"EFI PART", 1, 92, 0, 0, current, other, 6, DATA_LAST + 3, b"\x11" * 16, entries_lba, count, 128, zlib.crc32(entries[:count * 128]))
    struct.pack_into("<I", h, 16, zlib.crc32(bytes(h[:92])))
    return bytes(h)


def make(folder, data_blocks_fs, free_blocks, journal=True, third=None, count=4):
    entries = entry(HFS, b"\x01" * 16, SYSTEM_FIRST, DATA_FIRST - 1, 0, "System") + entry(HFS, b"\x02" * 16, DATA_FIRST, DATA_LAST, 3 << 48, "Data")
    entries += third or bytes(128)
    entries = entries.ljust(4 * 128, b"\0")
    if count == 2:  # what the driver shows on an iPhone 4s; behind the two entries anything may stand
        entries = entries[:256] + b"\xa5" * 256
    view = os.path.join(folder, "view")
    with open(view, "wb") as f:
        f.truncate(BLOCKS * BLOCK)
        f.seek(BLOCK); f.write(header(1, BLOCKS - 1, 2, entries, count))
        f.seek(2 * BLOCK); f.write(entries)
        f.seek((BLOCKS - 2) * BLOCK); f.write(entries)
        f.seek((BLOCKS - 1) * BLOCK); f.write(header(BLOCKS - 1, 1, BLOCKS - 2, entries, count))
    data = os.path.join(folder, "data")
    with open(data, "wb") as f:
        f.truncate(1 << 16)
        f.seek(1024)
        f.write(b"HX" + struct.pack(">HI", 5, 0x80002100 if journal else 0x80000100) + bytes(32) + struct.pack(">III", 4096, data_blocks_fs, free_blocks))
    medium = os.path.join(folder, "medium")
    with open(medium, "wb") as f:
        f.truncate(1 << 16)
        f.write(bytes.fromhex("6a9088cf8afd630ae351e24887e0b98b") + bytes(16) + struct.pack("<QI", MEDIA, 2))
    return view, data, medium


def ask(program, args, view, data, medium, requests, itself=None):
    """Report mode, then the requests as the computer sends them over the cable: the answers, as JSON."""
    import json
    env = dict(os.environ, ORCHARD_TEST_VIEW=view, ORCHARD_TEST_DATA=data, ORCHARD_TEST_MEDIUM=medium, ORCHARD_TEST_SYSTEM=data, ORCHARD_TEST_ARGS=args, ORCHARD_TEST_LINUX_NODE=view, ORCHARD_TEST_SERVE="1")
    if itself:
        env["ORCHARD_TEST_SELF"] = itself
    done = subprocess.run([program], env=env, input="".join(json.dumps(r) + "\n" for r in requests), capture_output=True, text=True, timeout=60)
    return [json.loads(line) for line in done.stdout.splitlines() if line.startswith("{")]


def entries_of(view):
    with open(view, "rb") as f:
        f.seek(2 * BLOCK)
        raw = f.read(4 * 128)
    return [raw[i:i + 128] for i in range(0, 512, 128)]


def run(program, folder, args, view, data, medium, key_store=None):
    env = dict(os.environ, **({} if key_store is None else {"ORCHARD_TEST_KEY_STORE": key_store}), ORCHARD_TEST_VIEW=view, ORCHARD_TEST_DATA=data, ORCHARD_TEST_MEDIUM=medium, ORCHARD_TEST_SYSTEM=data, ORCHARD_TEST_ARGS=args, ORCHARD_TEST_LINUX_NODE=view)
    done = subprocess.run([program], env=env, capture_output=True, text=True, timeout=60)
    return done.returncode, done.stdout


class Disk:
    """What a view holds: its blocks that are not all zero. The file is as
    large as the storage (16 GB) and sparse; only what was written is read."""

    def __init__(self, path):
        self.blocks = {}
        with open(path, "rb") as f:
            size, at = os.fstat(f.fileno()).st_size, 0
            while at < size:
                try:
                    start = os.lseek(f.fileno(), at, os.SEEK_DATA)
                except OSError:  # nothing written behind `at`
                    break
                at = os.lseek(f.fileno(), start, os.SEEK_HOLE)
                start -= start % BLOCK
                while start < at:
                    f.seek(start)
                    part = f.read(min(at - start, 1 << 24))
                    for i in range(0, len(part), BLOCK):
                        block = part[i:i + BLOCK]
                        if block.strip(b"\0"):
                            self.blocks[(start + i) // BLOCK] = block.ljust(BLOCK, b"\0")
                    start += len(part)

    def __eq__(self, other):
        return self.blocks == other.blocks

    def __getitem__(self, span):
        """Bytes within one block."""
        block, offset = divmod(span.start, BLOCK)
        return self.blocks.get(block, bytes(BLOCK))[offset:offset + span.stop - span.start]

    def changed(self, before):
        """The blocks that differ from `before`."""
        return sorted(i for i in self.blocks.keys() | before.blocks.keys() if self.blocks.get(i) != before.blocks.get(i))


def table(view):
    raw = Disk(view)
    out = []
    for lba, entries_lba in ((1, 2), (BLOCKS - 1, BLOCKS - 2)):
        h = raw[lba * BLOCK:lba * BLOCK + 92]
        assert zlib.crc32(h[:16] + bytes(4) + h[20:]) == struct.unpack_from("<I", h, 16)[0], "header checksum"
        count = struct.unpack_from("<I", h, 80)[0]
        entries = raw[entries_lba * BLOCK:entries_lba * BLOCK + 4 * 128]
        assert zlib.crc32(entries[:count * 128]) == struct.unpack_from("<I", h, 88)[0], "entries checksum"
        out.append(entries)
    assert out[0] == out[1], "the copy at the end differs"
    return [out[0][i:i + 128] for i in range(0, 512, 128)], raw


def main(program):
    fs_blocks = DATA_LAST - DATA_FIRST + 1
    full = fs_blocks * BLOCK
    three = 3 << 30
    failures = []

    def case(name, ok):
        print(("ok   " if ok else "FAIL ") + name)
        if not ok:
            failures.append(name)

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        before = Disk(disks[0])

        code, out = run(program, folder, "rd=md0", *disks)
        case("no argument only reports", code == 1 and "report only" in out and Disk(disks[0]) == before)
        case("the report names both entries and the chunk size", "1 System" in out and "2 Data" in out and "chunks of 16 MB" in out)

        code, out = run(program, folder, "rd=md0 orchard-data=%d orchard-table=0" % three, *disks)
        case("shrink only leaves the table", code == 0 and "DONE" in out and Disk(disks[0]) == before)

        code, out = run(program, folder, "rd=md0 orchard-data=%d" % three, *disks)
        entries, raw = table(disks[0])
        first, last, attributes = struct.unpack_from("<QQQ", entries[1], 32)
        lfirst, llast, lattributes = struct.unpack_from("<QQQ", entries[2], 32)
        case("an already shrunk Data goes on to the table", code == 0 and "already" in out and "DONE" in out)
        case("Data keeps its start, identity and attributes", first == DATA_FIRST and entries[1][:32] == HFS + b"\x02" * 16 and attributes == 3 << 48)
        case("Data is exactly the size asked", (last - first + 1) * BLOCK == three)
        case("Linux takes the rest and ends where Data ended", entries[2][:16] == LINUX and lfirst == last + 1 and llast == DATA_LAST and lattributes == 0)
        case("Linux has a name and a random identity", entries[2][56:66] == "Linux".encode("utf-16-le") and entries[2][16:32] != bytes(16))
        case("System and the fourth entry are untouched", entries[0] == before[2 * BLOCK:2 * BLOCK + 128] and entries[3] == bytes(128))
        changed = raw.changed(before)
        case("only the four table blocks changed", changed == [1, 2, BLOCKS - 2, BLOCKS - 1])

        after = raw
        code, out = run(program, folder, "rd=md0 orchard-data=%d" % three, *disks)
        case("a second run changes nothing", code == 0 and "already ends there" in out and Disk(disks[0]) == after)

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        code, out = run(program, folder, "orchard-data=%d" % (three - 5), *disks)
        entries, _ = table(disks[0])
        first, last = struct.unpack_from("<QQ", entries[1], 32)
        case("a size is rounded up to a whole chunk", code == 0 and (last - first + 1) * BLOCK == three)

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, three // BLOCK, three // BLOCK - 1000, count=2)
        before = Disk(disks[0])
        code, out = run(program, folder, "orchard-data=%d" % three, *disks)
        entries, raw = table(disks[0])
        counts = [struct.unpack("<I", raw[lba * BLOCK + 80:lba * BLOCK + 84])[0] for lba in (1, BLOCKS - 1)]
        first, last, attributes = struct.unpack_from("<QQQ", entries[1], 32)
        lfirst, llast = struct.unpack_from("<QQ", entries[2], 32)
        case("a table of two entries grows to four", code == 0 and "DONE" in out and counts == [4, 4])
        case("the grown table holds Data, Linux and one empty entry", (last - first + 1) * BLOCK == three and attributes == 3 << 48 and entries[2][:16] == LINUX and lfirst == last + 1 and llast == DATA_LAST and entries[3] == bytes(128))
        changed = raw.changed(before)
        case("growing changes only the four table blocks", changed == [1, 2, BLOCKS - 2, BLOCKS - 1])

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        original = Disk(disks[0])
        run(program, folder, "orchard-data=%d" % three, *disks)
        code, out = run(program, folder, "orchard-data=all", *disks)
        entries, raw = table(disks[0])
        first, last, attributes = struct.unpack_from("<QQQ", entries[1], 32)
        with open(disks[1], "rb") as f:
            f.seek(1024 + 44); blocks = struct.unpack(">I", f.read(4))[0]
        case("all gives the space back: the Linux entry is gone", code == 0 and "DONE" in out and entries[2] == bytes(128) and entries[3] == bytes(128))
        case("Data's entry ends where it ended before, identity and attributes kept", first == DATA_FIRST and last == DATA_LAST and attributes == 3 << 48 and entries[1][:32] == HFS + b"\x02" * 16)
        case("the table is byte for byte the one before the shrink", raw == original)
        case("Data's file system grew to its entry", blocks == fs_blocks and "growing Data" in out)
        code, out = run(program, folder, "orchard-data=all", *disks)
        case("all with nothing behind Data changes nothing", code == 0 and "nothing behind Data" in out and "already" in out and Disk(disks[0]) == original)

    for name, state, words in (("a key store with one group", "1", "fewer than 2 groups"), ("an unreadable key store", "", "not readable")):
        with tempfile.TemporaryDirectory() as folder:
            disks = make(folder, fs_blocks, fs_blocks - 200_000)
            before = Disk(disks[0])
            code, out = run(program, folder, "orchard-data=%d" % three, *disks, key_store=state)
            case("refused: " + name, "STOPPED" in out and words in out and Disk(disks[0]) == before)
    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        code, out = run(program, folder, "orchard-data=%d orchard-gate=0" % three, *disks, key_store="1")
        entries, _ = table(disks[0])
        case("orchard-gate=0 goes on with one group", "DONE" in out and "told to go on" in out and entries[2][:16] == LINUX)
    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        code, out = run(program, folder, "rd=md0", *disks)
        case("the report names the key store", "key store: 2 groups" in out)

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        hello, first = ask(program, "rd=md0", *disks, [{"hello": {"token": "x", "protocol": 1}}, {"snapshot": {}}])
        layout = first["ok"]["layout"]
        kinds = [(p["id"], p["kind"], p["firstLBA"], p["lastLBA"]) for p in layout["partitions"]]
        case("hello names protocol 1", hello["ok"]["protocol"] == 1)
        case("the storage report has Data where the container stands", kinds == [("p1", "other", SYSTEM_FIRST, DATA_FIRST - 1), ("p2", "apfs", DATA_FIRST, DATA_LAST)] and layout["backingPartitionID"] == "p2" and layout["sectorSize"] == BLOCK and layout["lastUsableLBA"] == DATA_LAST + 3)
        used = 200_000 * BLOCK
        least = used + used // 8 + (256 << 20)
        case("it gives Data's size, what is used and the least it can be", layout["containerBytes"] == full and layout["allocatedBytes"] == used and layout["minimumContainerBytes"] == -(-least // CHUNK) * CHUNK and first["ok"]["operation"] is None)

        answers = ask(program, "rd=md0", *disks, [{"hello": {"token": "x", "protocol": 1}}, {"split": {"apfs_bytes": three, "revision": "wrong", "replacing": []}},
                                               {"split": {"apfs_bytes": 4096, "revision": layout["revision"], "replacing": []}}])
        case("a split for another state of the storage is refused", answers[1]["error"]["message"] == "Storage changed." and answers[2]["error"]["message"].startswith("iOS cannot be resized") and entries_of(disks[0])[2] == bytes(128))

        answers = ask(program, "rd=md0", *disks, [{"hello": {"token": "x", "protocol": 1}}, {"split": {"apfs_bytes": three, "revision": layout["revision"], "replacing": []}}, {"snapshot": {}}])
        after = answers[2]["ok"]
        kinds = [(p["id"], p["kind"]) for p in after["layout"]["partitions"]]
        data_entry = after["layout"]["partitions"][1]
        case("a split over the cable shrinks Data and makes the Linux partition", answers[1] == {"ok": {}} and kinds == [("p1", "other"), ("p2", "apfs"), ("p3", "linux")] and (data_entry["lastLBA"] - data_entry["firstLBA"] + 1) * BLOCK == three and after["layout"]["containerBytes"] == three)
        case("the operation ends completed at the size asked", after["operation"]["status"] == "completed" and after["operation"]["plan"]["targetBytes"] == three and after["operation"]["observedCapacityBytes"] == three)

        smaller = three - (512 << 20)
        answers = ask(program, "rd=md0", *disks, [{"hello": {"token": "x", "protocol": 1}}, {"split": {"apfs_bytes": smaller, "revision": after["layout"]["revision"], "replacing": ["p3"]}}, {"snapshot": {}}])
        again = answers[2]["ok"]["layout"]
        data_entry, linux_entry = again["partitions"][1], again["partitions"][2]
        case("another size with Linux there: one Linux partition behind the new Data", len(again["partitions"]) == 3 and (data_entry["lastLBA"] - data_entry["firstLBA"] + 1) * BLOCK == smaller and linux_entry["firstLBA"] == data_entry["lastLBA"] + 1 and linux_entry["lastLBA"] == DATA_LAST)

        answers = ask(program, "rd=md0", *disks, [{"hello": {"token": "x", "protocol": 1}}, {"split": {"apfs_bytes": full, "revision": again["revision"], "replacing": ["p3"]}}, {"snapshot": {}}])
        back = answers[2]["ok"]["layout"]
        case("the whole room gives everything back", len(back["partitions"]) == 2 and back["partitions"][1]["lastLBA"] == DATA_LAST and back["containerBytes"] == full)

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        key = "0123456789abcdef" * 4
        itself = os.path.join(folder, "program")
        with open(itself, "wb") as f:
            f.write(open(program, "rb").read() + b"ORCHARD-TOKEN=" + key.encode())
        revision = ask(program, "rd=md0", *disks, [{"hello": {"token": key, "protocol": 1}}, {"snapshot": {}}], itself)[1]["ok"]["layout"]["revision"]
        split = {"split": {"apfs_bytes": three, "revision": revision, "replacing": []}}
        answers = ask(program, "rd=md0", *disks, [{"hello": {"token": "f" * 64, "protocol": 1}}, {"snapshot": {}}, split], itself)
        case("another computer's key: the storage is reported, a split refused", "layout" in answers[1]["ok"] and answers[2]["error"]["message"] == "This computer did not start the ramdisk." and entries_of(disks[0])[2] == bytes(128))
        answers = ask(program, "rd=md0", *disks, [{"hello": {"token": key, "protocol": 1}}, split], itself)
        case("the key written after the program allows the split", answers[1] == {"ok": {}})

    refusals = [
        ("too little room for what is used", dict(free=100_000), three, "at least"),
        ("no journal", dict(journal=False), three, "no journal"),
        ("larger than Data", dict(), full + (64 << 20), "smaller than asked"),
        ("a third entry already there", dict(third=entry(LINUX, b"\x09" * 16, DATA_LAST + 1, DATA_LAST + 2, 0, "Other")), three, "expected System and Data only"),
    ]
    for name, how, size, words in refusals:
        with tempfile.TemporaryDirectory() as folder:
            disks = make(folder, fs_blocks, how.get("free", fs_blocks - 200_000), how.get("journal", True), how.get("third"))
            before = Disk(disks[0])
            code, out = run(program, folder, "orchard-data=%d" % size, *disks)
            case("refused: " + name, "STOPPED" in out and words in out and Disk(disks[0]) == before)

    with tempfile.TemporaryDirectory() as folder:
        disks = make(folder, fs_blocks, fs_blocks - 200_000)
        with open(disks[0], "r+b") as f:
            f.seek(2 * BLOCK + 130); f.write(b"\xff")
        before = Disk(disks[0])
        code, out = run(program, folder, "orchard-data=%d" % three, *disks)
        case("refused: a table whose checksum differs", "STOPPED" in out and Disk(disks[0]) == before)

    print("%d failed" % len(failures))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
