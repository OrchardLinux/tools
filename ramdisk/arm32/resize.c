/* The 32-bit ramdisk resize (A5 to A6X: HFS+ on LwVM). Experimental, not
 * offered to users yet. It takes restored_external's place in Apple's
 * restore ramdisk and is told what to do by the kernel's boot arguments:
 *
 *   (nothing)             report only: every disk is opened for reading,
 *                         and Data is mounted read-only once, as a test
 *   orchard-data=BYTES    shrink iOS's Data volume to BYTES (rounded up to a
 *                         whole LwVM chunk), then give the space behind it
 *                         to one Linux partition
 *   orchard-table=0       with orchard-data: shrink only, leave the table
 *   orchard-data=all      back to iOS: every partition behind Data is
 *                         removed and Data grows over the space
 *   orchard-gate=0        change the table although the key store's state
 *                         speaks against it (see there)
 *
 * The shrink is the kernel's own (HFSIOC_RESIZE_VOLUME, what hfs_resize
 * calls). The table is changed through the GPT the LwVM driver shows at
 * /dev/rdisk0s1, the way gptfdisk does it under iOS: the driver writes the
 * real LwVM header itself.
 *
 * A 4s has no USB in this ramdisk, so the screen is the report: the program
 * never restarts the device, it stays up until Home and Power are held. A
 * shrink also tries to leave its lines in Data's
 * mobile/Media/orchard-resize.log (refused on the 4s, cause unknown).
 *
 * No 64-bit division anywhere: there is no compiler runtime to link (sizes
 * are powers of two, so shifts do). */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <net/if.h>
#include <netinet/in.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define HFS_RESIZE_VOLUME   _IOW('h', 2, uint64_t)
#define HFS_RESIZE_PROGRESS _IOR('h', 1, uint32_t)
#define DISK_BLOCK_SIZE     _IOR('d', 24, uint32_t)
#define DISK_BLOCK_COUNT    _IOR('d', 25, uint64_t)
#define DISK_SYNCHRONIZE    _IO('d', 22)

int fsctl(const char *path, unsigned long request, void *data, unsigned int options);
int unmount(const char *dir, int flags);
int sysctlbyname(const char *name, void *old, size_t *oldlen, void *new, size_t newlen);
void arc4random_buf(void *buf, size_t n);

#ifdef HOST_TEST
/* The Mac test build: the disks are files named by the environment, the
 * boot arguments come from ORCHARD_TEST_ARGS, and the kernel's shrink is
 * stood in for by rewriting the test volume's block count. */
static const char *test_path(const char *name, const char *otherwise)
{
	const char *path = getenv(name);
	return path ? path : otherwise;
}
#define VIEW   test_path("ORCHARD_TEST_VIEW", "/nonexistent")
#define MEDIUM test_path("ORCHARD_TEST_MEDIUM", "/nonexistent")
#define SYSTEM test_path("ORCHARD_TEST_SYSTEM", "/nonexistent")
#define DATA   test_path("ORCHARD_TEST_DATA", "/nonexistent")
#define DATA_BLOCK DATA
#define LINUX_NODE test_path("ORCHARD_TEST_LINUX_NODE", "/nonexistent")
#else
#define VIEW   "/dev/rdisk0s1"
#define MEDIUM "/dev/rdisk0"
#define SYSTEM "/dev/rdisk0s1s1"
#define DATA   "/dev/rdisk0s1s2"
#define DATA_BLOCK "/dev/disk0s1s2"
#define LINUX_NODE "/dev/disk0s1s3"
#endif
#define MOUNTED "/mnt2"
#define LOG_FILE MOUNTED "/mobile/Media/orchard-resize.log"

/* What the report says, and how a resize asked over the cable stands. In
 * memory shared with the processes forked later: the one that answers the
 * computer reads what the one that works writes. */
#define KEPT_MOST 32768
struct shared {
	size_t kept_bytes;
	char kept[KEPT_MOST];
	int status;             /* 0 none, 1 running, 2 completed, 3 failed */
	uint32_t percent;       /* the kernel's own progress of a shrink */
	uint64_t target, before;
};
static struct shared unshared, *sh = &unshared;
#define kept (sh->kept)
#define kept_bytes (sh->kept_bytes)
static int screen = 1;

static void say(const char *format, ...)
{
	char line[200];
	va_list args;
	va_start(args, format);
	int n = vsnprintf(line, sizeof line - 1, format, args);
	va_end(args);
	if (n < 0)
		return;
	if (n > (int)sizeof line - 2)
		n = sizeof line - 2;
	line[n++] = '\n';
	static const char prefix[] = "orchard: ";
	write(screen, prefix, sizeof prefix - 1);
	write(screen, line, n);
	if (kept_bytes + n <= sizeof kept) {
		memcpy(kept + kept_bytes, line, n);
		kept_bytes += n;
	}
}

static uint32_t le32(const uint8_t *p) { return p[0] | p[1] << 8 | p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t le64(const uint8_t *p) { return le32(p) | (uint64_t)le32(p + 4) << 32; }
static uint32_t be32(const uint8_t *p) { return (uint32_t)p[0] << 24 | p[1] << 16 | p[2] << 8 | p[3]; }
static void put32(uint8_t *p, uint32_t v) { p[0] = v; p[1] = v >> 8; p[2] = v >> 16; p[3] = v >> 24; }
static void put64(uint8_t *p, uint64_t v) { put32(p, (uint32_t)v); put32(p + 4, (uint32_t)(v >> 32)); }

/* log2 of a power of two; -1 for anything else. */
static int shift_of(uint64_t v)
{
	if (!v || (v & (v - 1)))
		return -1;
	int s = 0;
	while (!(v & 1)) {
		v >>= 1;
		s++;
	}
	return s;
}

static uint32_t megabytes(uint64_t bytes) { return (uint32_t)(bytes >> 20); }

static uint32_t crc32(const uint8_t *data, size_t count)
{
	uint32_t crc = 0xffffffff;
	for (size_t i = 0; i < count; i++) {
		crc ^= data[i];
		for (int bit = 0; bit < 8; bit++)
			crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320 : 0);
	}
	return ~crc;
}

/* Raw disks take whole, aligned blocks only. */
#define MOST_BLOCK 16384
static uint8_t scratch[MOST_BLOCK] __attribute__((aligned(MOST_BLOCK)));

/* ---- The boot arguments ---- */

static char bootargs[1024];

static void read_bootargs(void)
{
#ifdef HOST_TEST
	const char *given = getenv("ORCHARD_TEST_ARGS");
	snprintf(bootargs, sizeof bootargs, "%s", given ? given : "");
#else
	size_t size = sizeof bootargs - 1;
	if (sysctlbyname("kern.bootargs", bootargs, &size, 0, 0))
		bootargs[0] = 0;
#endif
}

/* The value of `name=` among the boot arguments; 0 where it is absent. */
static const char *argument(const char *name)
{
	size_t length = strlen(name);
	for (const char *at = bootargs; *at;) {
		while (*at == ' ')
			at++;
		if (!strncmp(at, name, length) && at[length] == '=')
			return at + length + 1;
		while (*at && *at != ' ')
			at++;
	}
	return 0;
}

/* ---- The Data volume's header ---- */

struct volume {
	char kind;              /* '+' or 'X' */
	uint32_t attributes, block_bytes, blocks, free_blocks;
	int block_shift;
	uint64_t bytes, used_bytes;
};

static int read_volume(const char *path, struct volume *v)
{
	int fd = open(path, O_RDONLY);
	if (fd < 0) {
		say("%s: open: %s", path, strerror(errno));
		return -1;
	}
	ssize_t got = pread(fd, scratch, sizeof scratch, 0);
	close(fd);
	if (got < 1536) {
		say("%s: read %d: %s", path, (int)got, strerror(errno));
		return -1;
	}
	const uint8_t *h = scratch + 1024;
	if (h[0] != 'H' || (h[1] != '+' && h[1] != 'X')) {
		say("%s: no HFS+ volume (%02x%02x)", path, h[0], h[1]);
		return -1;
	}
	v->kind = h[1];
	v->attributes = be32(h + 4);
	v->block_bytes = be32(h + 40);
	v->blocks = be32(h + 44);
	v->free_blocks = be32(h + 48);
	v->block_shift = shift_of(v->block_bytes);
	if (v->block_shift < 9 || v->free_blocks > v->blocks) {
		say("%s: header makes no sense (block %u)", path, v->block_bytes);
		return -1;
	}
	v->bytes = (uint64_t)v->blocks << v->block_shift;
	v->used_bytes = (uint64_t)(v->blocks - v->free_blocks) << v->block_shift;
	return 0;
}

static void say_volume(const char *path, const struct volume *v)
{
	say("%s: H%c %u MB, %u MB used", path, v->kind, megabytes(v->bytes), megabytes(v->used_bytes));
	say("  block %u, attributes %08x%s", v->block_bytes, v->attributes, (v->attributes & 0x2000) ? " journal" : " NO journal");
}

/* ---- The LwVM medium: only its size, for the chunk size ---- */

static const uint8_t LWVM_MAGIC[16] = { 0x6a, 0x90, 0x88, 0xcf, 0x8a, 0xfd, 0x63, 0x0a, 0xe3, 0x51, 0xe2, 0x48, 0x87, 0xe0, 0xb9, 0x8b };

/* The size of an LwVM chunk: the power of two that cuts the medium into at
 * most 1024 chunks. 0 where the medium's header can't be read. */
static uint64_t chunk_bytes(uint32_t *partitions)
{
	int fd = open(MEDIUM, O_RDONLY);
	if (fd < 0) {
		say("%s: open: %s", MEDIUM, strerror(errno));
		return 0;
	}
	ssize_t got = pread(fd, scratch, sizeof scratch, 0);
	close(fd);
	if (got < 4096 || memcmp(scratch, LWVM_MAGIC, 16)) {
		say("%s: no LwVM header (read %d)", MEDIUM, (int)got);
		return 0;
	}
	uint64_t media = le64(scratch + 0x20);
	if (partitions)
		*partitions = le32(scratch + 0x28);
	if (media < 8192)
		return 0;
	uint64_t shifted = (media - 1) >> 10, chunk = 1;
	while (shifted) {
		shifted >>= 1;
		chunk <<= 1;
	}
	return chunk;
}

/* ---- The table the LwVM driver shows ---- */

/* ---- The key store (effaceable storage) ----
 * A table change makes the LwVM driver save a key there. With fewer than two
 * groups that save rewrites the only copy, and a power cut in it loses the
 * keys: the check resize-hfs's iPhone 5 helper makes before its release.
 * IOKit and CoreFoundation are linked weakly; without them the state is
 * unreadable and the table is left alone. */
struct key_store {
	long long groups, generation, formatted;
};

#ifdef HOST_TEST
static int read_key_store(struct key_store *k)
{
	static int reads;
	const char *given = getenv("ORCHARD_TEST_KEY_STORE");
	if (given && !given[0])
		return 0;
	k->groups = given ? strtoll(given, 0, 10) : 2;
	k->generation = 7 + reads++;
	k->formatted = 1;
	return 1;
}
#else
#define WEAK __attribute__((weak_import))
extern void *CFStringCreateWithCString(void *allocator, const char *text, uint32_t encoding) WEAK;
extern void CFRelease(void *object) WEAK;
extern unsigned long CFGetTypeID(void *object) WEAK;
extern unsigned long CFNumberGetTypeID(void) WEAK;
extern unsigned long CFBooleanGetTypeID(void) WEAK;
extern unsigned char CFNumberGetValue(void *number, long type, void *value) WEAK;
extern unsigned char CFBooleanGetValue(void *boolean) WEAK;
extern void *IOServiceMatching(const char *name) WEAK;
extern unsigned int IOServiceGetMatchingService(unsigned int port, void *matching) WEAK;
extern void *IORegistryEntryCreateCFProperty(unsigned int entry, void *key, void *allocator, uint32_t options) WEAK;
extern int IOObjectRelease(unsigned int object) WEAK;

static long long key_store_number(unsigned int service, const char *name)
{
	long long value = -1;
	void *key = CFStringCreateWithCString(0, name, 0x0600 /* ASCII */);
	if (!key)
		return -1;
	void *property = IORegistryEntryCreateCFProperty(service, key, 0, 0);
	CFRelease(key);
	if (!property)
		return -1;
	if (CFGetTypeID(property) == CFNumberGetTypeID()) {
		if (!CFNumberGetValue(property, 4 /* 64-bit */, &value))
			value = -1;
	} else if (CFGetTypeID(property) == CFBooleanGetTypeID()) {
		value = CFBooleanGetValue(property) ? 1 : 0;
	}
	CFRelease(property);
	return value;
}

static int read_key_store(struct key_store *k)
{
	if (!IOServiceMatching || !IOServiceGetMatchingService || !IORegistryEntryCreateCFProperty || !IOObjectRelease ||
	    !CFStringCreateWithCString || !CFRelease || !CFGetTypeID || !CFNumberGetTypeID || !CFBooleanGetTypeID ||
	    !CFNumberGetValue || !CFBooleanGetValue)
		return 0;
	unsigned int service = IOServiceGetMatchingService(0, IOServiceMatching("AppleEffaceableStorage"));
	if (!service)
		return 0;
	k->groups = key_store_number(service, "GroupCount");
	k->generation = key_store_number(service, "Generation");
	k->formatted = key_store_number(service, "IsFormatted");
	IOObjectRelease(service);
	return 1;
}
#endif

static void say_key_store(void)
{
	struct key_store k;
	if (read_key_store(&k))
		say("key store: %lld groups, generation %lld, formatted %lld", k.groups, k.generation, k.formatted);
	else
		say("key store: not readable");
}

/* Whether the table may change, by the key store's state. orchard-gate=0
 * in the boot arguments turns the check off. */
static int key_store_allows(struct key_store *k)
{
	const char *gate = argument("orchard-gate");
	k->groups = k->generation = k->formatted = -1;
	const char *why = !read_key_store(k) ? "not readable" : k->formatted != 1 ? "not formatted" :
	                  k->groups < 2 ? "fewer than 2 groups, a power cut could lose the keys" : k->generation <= 0 ? "no generation" : 0;
	if (!why)
		return 1;
	if (gate && gate[0] == '0') {
		say("key store: %s; told to go on (orchard-gate=0)", why);
		return 1;
	}
	say("key store: %s; the table is left alone", why);
	return 0;
}

static const uint8_t HFS_TYPE[16] = { 0x00, 0x53, 0x46, 0x48, 0x00, 0x00, 0xaa, 0x11, 0xaa, 0x11, 0x00, 0x30, 0x65, 0x43, 0xec, 0xac };
static const uint8_t LINUX_TYPE[16] = { 0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4 };

#define MOST_ENTRIES_BYTES 65536
struct table {
	int fd;
	uint32_t block_bytes;
	int block_shift;
	uint64_t blocks;
	uint8_t header[MOST_BLOCK];
	uint64_t entries_lba, backup_lba;
	uint32_t entry_count, entry_bytes, entries_bytes;
	uint8_t entries[MOST_ENTRIES_BYTES];
};
static struct table table;
static uint8_t wide[MOST_ENTRIES_BYTES] __attribute__((aligned(MOST_BLOCK)));

static int read_blocks(int fd, uint64_t lba, int shift, uint8_t *into, uint32_t bytes)
{
	ssize_t got = pread(fd, wide, bytes, (off_t)(lba << shift));
	if (got != (ssize_t)bytes)
		return -1;
	memcpy(into, wide, bytes);
	return 0;
}

static int write_blocks(int fd, uint64_t lba, int shift, const uint8_t *from, uint32_t bytes)
{
	memcpy(wide, from, bytes);
	return pwrite(fd, wide, bytes, (off_t)(lba << shift)) == (ssize_t)bytes ? 0 : -1;
}

/* A header block's own checks; fills nothing. */
static int header_holds(const uint8_t *h, uint32_t block_bytes)
{
	if (memcmp(h, "EFI PART", 8))
		return 0;
	uint32_t size = le32(h + 12);
	if (size < 92 || size > block_bytes)
		return 0;
	uint8_t copy[MOST_BLOCK];
	memcpy(copy, h, size);
	memset(copy + 16, 0, 4);
	return crc32(copy, size) == le32(h + 16);
}

static void seal_header(uint8_t *h)
{
	uint32_t size = le32(h + 12);
	memset(h + 16, 0, 4);
	put32(h + 16, crc32(h, size));
}

static int open_table(int flags)
{
	struct table *t = &table;
	t->fd = open(VIEW, flags);
	if (t->fd < 0) {
		say("%s: open: %s", VIEW, strerror(errno));
		return -1;
	}
#ifdef HOST_TEST
	struct stat st;
	fstat(t->fd, &st);
	t->block_bytes = 4096;
	t->blocks = (uint64_t)st.st_size >> 12;
#else
	if (ioctl(t->fd, DISK_BLOCK_SIZE, &t->block_bytes) || ioctl(t->fd, DISK_BLOCK_COUNT, &t->blocks)) {
		say("%s: size: %s", VIEW, strerror(errno));
		return -1;
	}
#endif
	t->block_shift = shift_of(t->block_bytes);
	if (t->block_shift < 9 || t->block_bytes > MOST_BLOCK) {
		say("%s: block size %u", VIEW, t->block_bytes);
		return -1;
	}
	if (read_blocks(t->fd, 1, t->block_shift, t->header, t->block_bytes)) {
		say("%s: reading the header: %s", VIEW, strerror(errno));
		return -1;
	}
	if (!header_holds(t->header, t->block_bytes)) {
		say("%s: no table with a good checksum", VIEW);
		return -1;
	}
	t->backup_lba = le64(t->header + 32);
	t->entries_lba = le64(t->header + 72);
	t->entry_count = le32(t->header + 80);
	t->entry_bytes = le32(t->header + 84);
	if (t->entry_bytes < 128 || t->entry_bytes > 4096 || !t->entry_count || t->entry_count > 512 ||
	    t->entry_count * t->entry_bytes > MOST_ENTRIES_BYTES) {
		say("%s: %u entries of %u bytes", VIEW, t->entry_count, t->entry_bytes);
		return -1;
	}
	uint32_t bytes = t->entry_count * t->entry_bytes;
	t->entries_bytes = (bytes + t->block_bytes - 1) & ~(t->block_bytes - 1);
	if (read_blocks(t->fd, t->entries_lba, t->block_shift, t->entries, t->entries_bytes)) {
		say("%s: reading the entries: %s", VIEW, strerror(errno));
		return -1;
	}
	if (crc32(t->entries, bytes) != le32(t->header + 88)) {
		say("%s: the entries' checksum differs", VIEW);
		return -1;
	}
	return 0;
}

static uint8_t *entry(uint32_t index) { return table.entries + index * table.entry_bytes; }

static int entry_used(uint32_t index)
{
	static const uint8_t none[16];
	return memcmp(entry(index), none, 16) != 0;
}

static void say_table(void)
{
	struct table *t = &table;
	say("%s: block %u, %u MB", VIEW, t->block_bytes, megabytes(t->blocks << t->block_shift));
	say("  revision %08x, usable %llu..%llu, backup at %llu", le32(t->header + 8),
	    (unsigned long long)le64(t->header + 40), (unsigned long long)le64(t->header + 48), (unsigned long long)t->backup_lba);
	say("  %u entries of %u bytes at block %llu", t->entry_count, t->entry_bytes, (unsigned long long)t->entries_lba);
	for (uint32_t i = 0; i < t->entry_count; i++) {
		if (!entry_used(i))
			continue;
		const uint8_t *e = entry(i);
		char name[37];
		int n = 0;
		for (; n < 36 && e[56 + 2 * n]; n++)
			name[n] = e[56 + 2 * n] < 0x7f && !e[57 + 2 * n] ? e[56 + 2 * n] : '?';
		name[n] = 0;
		uint64_t first = le64(e + 32), last = le64(e + 40);
		say("  %u %s: %llu..%llu, %u MB", i + 1, name, (unsigned long long)first, (unsigned long long)last,
		    megabytes((last - first + 1) << t->block_shift));
		say("    type %08x attributes %08x%08x", le32(e), le32(e + 52), le32(e + 48));
	}
}

/* Data ends at `data_bytes` behind its start; one Linux entry takes what
 * Data gives up, and never a block past Data's old end (a table that
 * reaches further keeps iOS from starting, as Project Cascadia measured).
 * 1 = written, 0 = it was like that already, -1 = refused or failed. */
static int change_entries(uint64_t data_bytes, uint64_t chunk);
static int return_entries(void);
static int write_table(uint32_t old_count);

static int change_table(uint64_t data_bytes, uint64_t chunk)
{
	if (open_table(O_RDWR)) {
		if (table.fd >= 0)
			close(table.fd);
		return -1;
	}
	/* Closed on every way out: the driver looks at the table again when the
	 * last writer lets go of the disk. */
	struct key_store before;
	int done = -1;
	if (key_store_allows(&before))
		done = data_bytes ? change_entries(data_bytes, chunk) : return_entries();
	close(table.fd);
	if (done <= 0)
		return done;
	say("table: written");

	/* The driver takes the change over on the next read inside a partition. */
	int fd = open(SYSTEM, O_RDONLY);
	if (fd >= 0) {
		pread(fd, scratch, sizeof scratch, 0);
		close(fd);
	}
	sync();
	struct key_store after;
	if (read_key_store(&after))
		say("key store: generation %lld -> %lld%s", before.generation, after.generation,
		    after.generation > before.generation ? "" : ": it did NOT rise, iOS has not saved the new table's key");
	return 1;
}

/* Everything behind Data goes back to Data: its entry ends where the last
 * of them ended. 1 = written, 0 = nothing behind Data, -1 = refused. */
static int return_entries(void)
{
	struct table *t = &table;
	uint8_t *data = entry(1);
	if (t->entry_count < 2 || !entry_used(0) || !entry_used(1) || memcmp(data, HFS_TYPE, 16)) {
		say("table: not System and Data first; nothing written");
		return -1;
	}
	uint64_t last = le64(data + 40), new_last = last, usable = le64(t->header + 48);
	uint32_t behind = 0;
	for (uint32_t i = 2; i < t->entry_count; i++) {
		if (!entry_used(i))
			continue;
		uint64_t first = le64(entry(i) + 32), end = le64(entry(i) + 40);
		if (!memcmp(entry(i), HFS_TYPE, 16) || first <= last || end < first || end > usable) {
			say("table: entry %u is none of ours to remove; nothing written", i + 1);
			return -1;
		}
		if (end > new_last)
			new_last = end;
		behind++;
	}
	if (!behind) {
		say("table: nothing behind Data");
		return 0;
	}
	for (uint32_t i = 2; i < t->entry_count; i++)
		memset(entry(i), 0, t->entry_bytes);
	put64(data + 40, new_last);
	if (write_table(t->entry_count))
		return -1;
	say("table: %u entries behind Data removed, Data ends at block %llu", behind, (unsigned long long)new_last);
	return 1;
}

static int change_entries(uint64_t data_bytes, uint64_t chunk)
{
	struct table *t = &table;
	uint32_t used = 0;
	for (uint32_t i = 0; i < t->entry_count; i++)
		used += entry_used(i);
	uint8_t *data = entry(1), *linux_entry = entry(2);
	if (used < 2 || !entry_used(0) || !entry_used(1) || memcmp(data, HFS_TYPE, 16)) {
		say("table: not System and Data first; nothing written");
		return -1;
	}
	uint64_t first = le64(data + 32), last = le64(data + 40);
	uint64_t blocks = data_bytes >> t->block_shift, new_last = first + blocks - 1;
	if (!blocks || (blocks << t->block_shift) != data_bytes || (data_bytes & (chunk - 1))) {
		say("table: %llu bytes is no whole number of chunks", (unsigned long long)data_bytes);
		return -1;
	}
	if (used == 3 && entry_used(2) && !memcmp(linux_entry, LINUX_TYPE, 16) && last == new_last && le64(linux_entry + 32) == last + 1) {
		say("table: Data already ends there, with Linux behind it");
		return 0;
	}
	if (used != 2) {
		say("table: %u entries, expected System and Data only; nothing written", used);
		return -1;
	}
	if (new_last >= last) {
		say("table: Data's entry is no larger than that; nothing written");
		return -1;
	}
	/* The driver's table has as many entries as the medium has partitions
	 * (two on the iPhone 4s, measured). A third needs a longer table: four
	 * entries, where the blocks before the first usable one hold them. */
	uint32_t old_count = t->entry_count;
	if (t->entry_count < 3) {
		uint32_t grown = 4, bytes = grown * t->entry_bytes;
		uint64_t room = (le64(t->header + 40) - t->entries_lba) << t->block_shift;
		if (bytes > t->entries_bytes || bytes > room) {
			say("table: %u entries and no room for a third; nothing written", t->entry_count);
			return -1;
		}
		memset(t->entries + old_count * t->entry_bytes, 0, bytes - old_count * t->entry_bytes);
		t->entry_count = grown;
		put32(t->header + 80, grown);
		say("table: %u entries become %u", old_count, grown);
	}

	put64(data + 40, new_last);
	memset(linux_entry, 0, t->entry_bytes);
	memcpy(linux_entry, LINUX_TYPE, 16);
	arc4random_buf(linux_entry + 16, 16);
	linux_entry[16 + 7] = (linux_entry[16 + 7] & 0x0f) | 0x40;
	linux_entry[16 + 8] = (linux_entry[16 + 8] & 0x3f) | 0x80;
	put64(linux_entry + 32, new_last + 1);
	put64(linux_entry + 40, last);
	static const char name[] = "Linux";
	for (size_t i = 0; i < sizeof name - 1; i++)
		linux_entry[56 + 2 * i] = name[i];
	if (write_table(old_count))
		return -1;
	say("table: Data ends at block %llu, Linux %llu..%llu", (unsigned long long)new_last, (unsigned long long)(new_last + 1), (unsigned long long)last);
	return 1;
}

/* Both copies of the entries and their headers, from `table`. `old_count`
 * is the entry count the copy at the end still names. */
static int write_table(uint32_t old_count)
{
	struct table *t = &table;
	uint32_t checksum = crc32(t->entries, t->entry_count * t->entry_bytes);

	/* gptfdisk's order: the copy at the end first, then the table itself. */
	uint8_t backup[MOST_BLOCK];
	if (t->backup_lba > 1 && t->backup_lba < t->blocks && !read_blocks(t->fd, t->backup_lba, t->block_shift, backup, t->block_bytes) &&
	    header_holds(backup, t->block_bytes) && le32(backup + 80) == old_count && le32(backup + 84) == t->entry_bytes) {
		uint64_t backup_entries = le64(backup + 72);
		put32(backup + 80, t->entry_count);
		put32(backup + 88, checksum);
		seal_header(backup);
		if (write_blocks(t->fd, backup_entries, t->block_shift, t->entries, t->entries_bytes) ||
		    write_blocks(t->fd, t->backup_lba, t->block_shift, backup, t->block_bytes))
			say("table: the copy at the end was not written: %s", strerror(errno));
	} else {
		say("table: no copy at the end to update");
	}
	put32(t->header + 88, checksum);
	seal_header(t->header);
	if (write_blocks(t->fd, t->entries_lba, t->block_shift, t->entries, t->entries_bytes)) {
		say("table: writing the entries: %s", strerror(errno));
		return -1;
	}
	if (write_blocks(t->fd, 1, t->block_shift, t->header, t->block_bytes)) {
		say("table: writing the header: %s", strerror(errno));
		return -1;
	}
	fsync(t->fd);
#ifndef HOST_TEST
	ioctl(t->fd, DISK_SYNCHRONIZE);
#endif
	return 0;
}

/* What the driver made of it: the table read again, the new disk node, and
 * the count of partitions in the medium's own header. */
static int check_table(uint64_t data_bytes)
{
	if (open_table(O_RDONLY))
		return -1;
	close(table.fd);
	say_table();
	const uint8_t *data = entry(1), *linux_entry = entry(2);
	uint64_t size = (le64(data + 40) - le64(data + 32) + 1) << table.block_shift;
	if (size != data_bytes || !entry_used(2) || memcmp(linux_entry, LINUX_TYPE, 16)) {
		say("table: reads back differently: NOT changed");
		return -1;
	}
	int node = -1;
	for (int i = 0; i < 10 && (node = access(LINUX_NODE, F_OK)); i++)
		sleep(1);
	say("%s: %s", LINUX_NODE, node ? "not there" : "there");
	uint32_t partitions = 0;
	if (chunk_bytes(&partitions))
		say("%s: the LwVM header counts %u partitions", MEDIUM, partitions);
	return 0;
}

/* After everything behind Data went back: the size of Data's entry, once
 * the table reads back with nothing behind it and Data's disk has that
 * size. 0 = it does not. */
static uint64_t returned_bytes(void)
{
	if (open_table(O_RDONLY))
		return 0;
	close(table.fd);
	say_table();
	for (uint32_t i = 2; i < table.entry_count; i++) {
		if (entry_used(i)) {
			say("table: reads back with entry %u still there: NOT changed", i + 1);
			return 0;
		}
	}
	const uint8_t *data = entry(1);
	uint64_t size = (le64(data + 40) - le64(data + 32) + 1) << table.block_shift;
#ifndef HOST_TEST
	uint64_t have = 0;
	for (int i = 0; i < 10 && have < size; i++) {
		uint32_t block = 0;
		uint64_t blocks = 0;
		int fd = open(DATA, O_RDONLY);
		if (fd >= 0) {
			if (!ioctl(fd, DISK_BLOCK_SIZE, &block) && !ioctl(fd, DISK_BLOCK_COUNT, &blocks))
				have = blocks * block;
			close(fd);
		}
		if (have < size)
			sleep(1);
	}
	say("%s: %u MB", DATA, megabytes(have));
	if (have < size) {
		say("Data's disk has not grown to its entry's %u MB", megabytes(size));
		return 0;
	}
#endif
	return size;
}

/* ---- Programs of the ramdisk ---- */

static int run(char *const argv[])
{
#ifdef HOST_TEST
	(void)argv;
	return 0;
#else
	char *const env[] = { 0 };
	pid_t child;
	int status = -1, failed = posix_spawn(&child, argv[0], 0, 0, argv, env);
	if (failed) {
		say("%s: %s", argv[0], strerror(failed));
		return -1;
	}
	while (waitpid(child, &status, 0) < 0 && errno == EINTR)
		;
	return status;
#endif
}

static int mounted;

static int mount_data(int read_only)
{
	if (mounted)
		return 0;
	mkdir(MOUNTED, 0755);
	char *const writable[] = { "/sbin/mount_hfs", (char *)DATA_BLOCK, MOUNTED, 0 };
	char *const reading[] = { "/sbin/mount_hfs", "-o", "ro", (char *)DATA_BLOCK, MOUNTED, 0 };
	int status = run(read_only ? reading : writable);
	if (status) {
		say("mounting Data: status %04x", status);
		return -1;
	}
	mounted = 1;
	return 0;
}

static int unmount_data(void)
{
	if (!mounted)
		return 0;
#ifndef HOST_TEST
	sync();
	for (int i = 0; i < 10; i++) {
		if (!unmount(MOUNTED, 0)) {
			mounted = 0;
			return 0;
		}
		sleep(1);
	}
	say("unmounting Data: %s", strerror(errno));
	return -1;
#else
	mounted = 0;
	return 0;
#endif
}

/* The report so far, where iOS hands it out over USB. Data is mounted. */
static void keep_log(void)
{
#ifndef HOST_TEST
	int fd = open(LOG_FILE, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	if (fd < 0) {
		say("log file: %s", strerror(errno));
		return;
	}
	write(fd, kept, kept_bytes);
	fchown(fd, 501, 501);
	fsync(fd);
	close(fd);
#endif
}

/* ---- The shrink ---- */

/* Says how far the kernel's shrink is, until it is killed. */
#ifndef HOST_TEST
static pid_t watch_shrink(void)
{
	pid_t child = fork();
	if (child)
		return child;
	uint32_t last = 0xffffffff;
	for (;;) {
		sleep(2);
		uint32_t progress = 0;
		if (!fsctl(MOUNTED, HFS_RESIZE_PROGRESS, &progress, 0) && progress != last) {
			say("shrinking: %u%%", progress);
			sh->percent = progress;
			last = progress;
		}
	}
}
#endif

/* 0 = Data's file system is `target` bytes now (or was already). It grows
 * only where `grow` says so: giving the space back to iOS. */
static int shrink(uint64_t target, const struct volume *before, int grow)
{
	if (before->bytes == target) {
		say("Data is %u MB already", megabytes(target));
		return 0;
	}
	if (target > before->bytes && !grow) {
		say("Data is %u MB, smaller than asked: nothing done", megabytes(before->bytes));
		return -1;
	}
	/* The kernel needs free room to move blocks into; an eighth of what is
	 * used and 256 MB on top is this program's own caution. */
	uint64_t least = before->used_bytes + (before->used_bytes >> 3) + (256u << 20);
	if (target < least) {
		say("Data needs %u MB at least: nothing done", megabytes(least));
		return -1;
	}
	if (!(before->attributes & 0x2000)) {
		say("Data has no journal: the kernel can't resize it");
		return -1;
	}
	if (target & (before->block_bytes - 1)) {
		say("the size is no whole number of Data's blocks");
		return -1;
	}
	if (mount_data(0))
		return -1;
	say("%s Data %u -> %u MB", target < before->bytes ? "shrinking" : "growing", megabytes(before->bytes), megabytes(target));
	keep_log();
#ifdef HOST_TEST
	/* Stands in for the kernel: the test volume's block count. */
	int fd = open(DATA, O_RDWR), failed = 0, why = 0;
	uint32_t blocks = (uint32_t)(target >> before->block_shift), free_blocks = before->free_blocks - (before->blocks - blocks);
	uint8_t counts[8] = { blocks >> 24, blocks >> 16, blocks >> 8, blocks, free_blocks >> 24, free_blocks >> 16, free_blocks >> 8, free_blocks };
	pwrite(fd, counts, 8, 1024 + 44);
	close(fd);
#else
	pid_t watcher = watch_shrink();
	uint64_t size = target;
	int failed = fsctl(MOUNTED, HFS_RESIZE_VOLUME, &size, 0), why = errno;
	if (watcher > 0) {
		kill(watcher, SIGKILL);
		waitpid(watcher, 0, 0);
	}
#endif
	if (failed)
		say("the kernel refused the resize: %s (%d)", strerror(why), why);
	else
		say("the kernel resized Data");
	keep_log();
	if (unmount_data())
		return -1;
	if (failed)
		return -1;
	struct volume after;
	if (read_volume(DATA, &after))
		return -1;
	say_volume(DATA, &after);
	if (after.bytes != target) {
		say("Data reads back as %llu bytes, not %llu", (unsigned long long)after.bytes, (unsigned long long)target);
		return -1;
	}
#ifndef HOST_TEST
	if (!access("/sbin/fsck_hfs", X_OK)) {
		say("checking Data (fsck_hfs, reads only)");
		char *const argv[] = { "/sbin/fsck_hfs", "-n", "-f", DATA, 0 };
		int status = run(argv);
		say("fsck_hfs: status %04x", status);
		if (status)
			return -1;
	}
#endif
	return 0;
}

/* ---- */

static void report(void)
{
	struct volume v;
	if (!read_volume(SYSTEM, &v))
		say_volume(SYSTEM, &v);
	if (!read_volume(DATA, &v))
		say_volume(DATA, &v);
	uint32_t partitions = 0;
	uint64_t chunk = chunk_bytes(&partitions);
	if (chunk)
		say("%s: LwVM, %u partitions, chunks of %u MB", MEDIUM, partitions, megabytes(chunk));
	if (!open_table(O_RDONLY)) {
		close(table.fd);
		say_table();
	}
	say_key_store();
}

/* Whether this ramdisk can mount Data at all, before anything depends on
 * it. Read-only; the kernel still replays Data's journal where iOS left
 * one, as iOS's own next start would. */
static void try_mount(void)
{
	if (mount_data(1))
		return;
	say("Data mounts read-only: %s", access(MOUNTED "/mobile", F_OK) ? "but has no mobile folder" : "mobile is there");
	unmount_data();
}

/* One resize: `asked` is a size in bytes for Data, or "all" for everything
 * back to iOS. 0 = done, -1 = stopped, 1 = nothing to work with. */
static int resize_as(const char *asked, int with_table)
{
	uint64_t chunk = chunk_bytes(0);
	struct volume before;
	if (!chunk || read_volume(DATA, &before))
		return 1;
	uint64_t target;
	int done;
	sh->before = before.bytes;
	if (!strncmp(asked, "all", 3) && (!asked[3] || asked[3] == ' ')) {
		/* Back to iOS: the table first, the file system can only grow into
		 * a partition that is larger already. */
		done = change_table(0, chunk);
		target = done < 0 ? before.bytes : returned_bytes();
		if (!target)
			done = -1;
		sh->target = target;
		if (done >= 0)
			done = shrink(target, &before, 1);
	} else {
		target = strtoull(asked, 0, 10);
		target = (target + chunk - 1) & ~(chunk - 1);
		if (!target)
			return 1;
		sh->target = target;
		done = shrink(target, &before, 0);
		if (!done && with_table) {
			done = change_table(target, chunk);
			if (done >= 0)
				done = check_table(target);
		}
	}
	say(done ? "STOPPED: see above" : "DONE: Data is %u MB", megabytes(target));
	return done ? -1 : 0;
}

/* ---- The computer, over the cable ----
 * As the 64-bit ramdisk program does it (ramdisk/orchard-ramdisk.c): 127.0.0.1
 * on lo0, the USB multiplexer's interface from the system's own
 * configuration, and one line of JSON per request on port 1082. For now
 * only what reads: status, ping, log; and restart. Never returns. */
#ifndef HOST_TEST
extern int IOUSBDeviceControllerCreate(void *allocator, void **controller) WEAK;
extern void *IOUSBDeviceDescriptionCreateFromControllerWithType(void *allocator, void *controller, void *type) WEAK;
extern void *IOUSBDeviceDescriptionCreateFromDefaults(void *allocator) WEAK;
extern int IOUSBDeviceControllerSetDescription(void *controller, void *description) WEAK;
extern unsigned int IORegistryEntryFromPath(unsigned int port, const char *path) WEAK;
extern unsigned long CFDataGetTypeID(void) WEAK;
extern long CFDataGetLength(void *data) WEAK;
extern const uint8_t *CFDataGetBytePtr(void *data) WEAK;
int reboot(int how);

static void loopback_up(void)
{
	int s = socket(AF_INET, SOCK_DGRAM, 0);
	struct ifreq r;
	memset(&r, 0, sizeof r);
	memcpy(r.ifr_name, "lo0", 4);
	int got = ioctl(s, SIOCGIFFLAGS, &r);
	r.ifr_flags |= IFF_UP | IFF_RUNNING;
	int up = ioctl(s, SIOCSIFFLAGS, &r);
	struct ifaliasreq a;
	memset(&a, 0, sizeof a);
	memcpy(a.ifra_name, "lo0", 4);
	struct sockaddr_in *address = (struct sockaddr_in *)&a.ifra_addr, *mask = (struct sockaddr_in *)&a.ifra_mask;
	address->sin_len = mask->sin_len = sizeof *address;
	address->sin_family = mask->sin_family = AF_INET;
	address->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	mask->sin_addr.s_addr = htonl(0xff000000);
	int set = ioctl(s, SIOCAIFADDR, &a);
	say("lo0: flags read %d, up %d, 127.0.0.1 %d", got, up, set);
	close(s);
}

static void usb_up(void)
{
	if (!IOUSBDeviceControllerCreate || !IOUSBDeviceControllerSetDescription || !CFStringCreateWithCString) {
		say("USB: this system has no controller calls");
		return;
	}
	void *controller = 0;
	int status = -1;
	for (int i = 0; !controller && i < 20 && (status = IOUSBDeviceControllerCreate(0, &controller)); i++)
		sleep(1);
	say("USB device controller: 0x%x", status);
	if (!controller)
		return;
	void *description = 0;
	if (IOUSBDeviceDescriptionCreateFromControllerWithType) {
		void *type = CFStringCreateWithCString(0, "standardMuxOnly", 0x0600);
		description = IOUSBDeviceDescriptionCreateFromControllerWithType(0, controller, type);
		say("USB description standardMuxOnly: %s", description ? "made" : "none");
	}
	if (!description && IOUSBDeviceDescriptionCreateFromDefaults) {
		description = IOUSBDeviceDescriptionCreateFromDefaults(0);
		say("USB description from the system's defaults: %s", description ? "made" : "none");
	}
	if (description)
		say("USB description set: 0x%x", IOUSBDeviceControllerSetDescription(controller, description));
}

static void ecid_text(char *out, size_t most)
{
	out[0] = 0;
	if (!IORegistryEntryFromPath || !CFDataGetTypeID || !CFDataGetLength || !CFDataGetBytePtr || !CFStringCreateWithCString)
		return;
	unsigned int chosen = IORegistryEntryFromPath(0, "IODeviceTree:/chosen");
	if (!chosen)
		return;
	void *key = CFStringCreateWithCString(0, "unique-chip-id", 0x0600);
	void *value = key ? IORegistryEntryCreateCFProperty(chosen, key, 0, 0) : 0;
	if (value && CFGetTypeID(value) == CFDataGetTypeID() && CFDataGetLength(value) >= 8)
		snprintf(out, most, "%llx", (unsigned long long)le64(CFDataGetBytePtr(value)));
	if (value)
		CFRelease(value);
	if (key)
		CFRelease(key);
	IOObjectRelease(chosen);
}

#endif

static void send_all(int fd, const char *text, size_t count)
{
	while (count) {
		ssize_t wrote = write(fd, text, count);
		if (wrote <= 0)
			return;
		text += wrote;
		count -= wrote;
	}
}

/* The storage as the computer's resize reads it from the 64-bit program
 * (crates/runtime/src/companion.rs, StorageLayout): Data stands where the
 * APFS container stands there. 0 where the disks can't be read. */
static char revision[20];

static size_t layout_json(char *out, size_t room)
{
	struct volume data;
	uint64_t chunk = chunk_bytes(0);
	if (!chunk || read_volume(DATA, &data) || open_table(O_RDONLY))
		return 0;
	close(table.fd);
	struct table *t = &table;
	char machine[32] = "unknown";
	size_t length = sizeof machine;
	sysctlbyname("hw.machine", machine, &length, 0, 0);
	snprintf(revision, sizeof revision, "%08x%08x", le32(t->header + 16), le32(t->header + 88));
	uint64_t least = data.used_bytes + (data.used_bytes >> 3) + (256u << 20);
	least = (least + chunk - 1) & ~(chunk - 1);
	size_t n = snprintf(out, room, "{\"revision\":\"%s\",\"diskID\":\"lwvm\",\"diskName\":\"disk0s1\",\"deviceName\":\"%s\","
	                    "\"sectorSize\":%u,\"totalBlocks\":%llu,\"firstUsableLBA\":%llu,\"lastUsableLBA\":%llu,\"chunkBytes\":%llu,\"partitions\":[",
	                    revision, machine, t->block_bytes, (unsigned long long)t->blocks, (unsigned long long)le64(t->header + 40),
	                    (unsigned long long)le64(t->header + 48), (unsigned long long)chunk);
	for (uint32_t i = 0, shown = 0; i < t->entry_count && n < room; i++) {
		if (!entry_used(i))
			continue;
		const uint8_t *e = entry(i);
		char name[37];
		int c = 0;
		for (; c < 36 && e[56 + 2 * c]; c++)
			name[c] = e[56 + 2 * c] >= 0x20 && e[56 + 2 * c] < 0x7f && e[56 + 2 * c] != '"' && e[56 + 2 * c] != '\\' && !e[57 + 2 * c] ? e[56 + 2 * c] : '?';
		name[c] = 0;
		int hfs = !memcmp(e, HFS_TYPE, 16);
		n += snprintf(out + n, room - n, "%s{\"id\":\"p%u\",\"name\":\"%s\",\"bsdName\":\"disk0s1s%u\",\"kind\":\"%s\","
		              "\"firstLBA\":%llu,\"lastLBA\":%llu,\"typeGUID\":\"%08x\",\"contents\":\"%s\"}",
		              shown++ ? "," : "", i + 1, name, i + 1, i == 1 && hfs ? "apfs" : i >= 2 && !hfs ? "linux" : "other",
		              (unsigned long long)le64(e + 32), (unsigned long long)le64(e + 40), le32(e), hfs ? "HFS+" : "");
	}
	if (n < room)
		n += snprintf(out + n, room - n, "],\"containerID\":\"data\",\"backingPartitionID\":\"p2\",\"containerBytes\":%llu,"
		              "\"allocatedBytes\":%llu,\"minimumContainerBytes\":%llu,\"growthSupported\":true,\"issue\":null}",
		              (unsigned long long)data.bytes, (unsigned long long)data.used_bytes, (unsigned long long)least);
	return n < room ? n : 0;
}

static size_t operation_json(char *out, size_t room)
{
	static const char *const names[] = { "", "running", "completed", "failed" };
	if (!sh->status)
		return snprintf(out, room, "null");
	/* How far, in bytes: the kernel says a percent of the blocks it moves.
	 * 41/4096 stands for 1/100 (no division here). */
	uint64_t gone = sh->before > sh->target ? ((sh->before - sh->target) >> 12) * 41 * sh->percent : 0;
	uint64_t observed = sh->status == 2 ? sh->target : sh->before - gone;
	return snprintf(out, room, "{\"id\":\"ramdisk\",\"status\":\"%s\",\"message\":null,\"plan\":{\"targetBytes\":%llu,"
	                "\"before\":{\"containerBytes\":%llu}},\"observedCapacityBytes\":%llu,\"apfsStep\":{\"targetBytes\":%llu}}",
	                names[sh->status], (unsigned long long)sh->target, (unsigned long long)sh->before,
	                (unsigned long long)observed, (unsigned long long)sh->target);
}

/* The computer's key for requests that change the storage: 64 characters
 * behind the mark, which it writes after the program in the program's own
 * file (outside its signature), as for the 64-bit program. A program with
 * none takes any hello (a build run by hand). */
#ifdef HOST_TEST
#define SELF getenv("ORCHARD_TEST_SELF")
#else
#define SELF "/usr/local/bin/restored_external"
#endif
static char token[65];

static void read_token(void)
{
	static char file[256 << 10];
	static const char mark[] = "ORCHARD-TOKEN=";
	const char *self = SELF;
	int fd = self ? open(self, O_RDONLY) : -1;
	if (fd < 0)
		return;
	long n = 0, got;
	while (n < (long)sizeof file && (got = read(fd, file + n, sizeof file - n)) > 0)
		n += got;
	close(fd);
	for (long i = 0; i + 14 + 64 <= n; i++)
		if (!memcmp(file + i, mark, 14))
			memcpy(token, file + i + 14, 64);
}

static int token_fits(const char *line)
{
	if (!token[0])
		return 1;
	const char *given = strstr(line, "\"token\"");
	given = given ? strchr(given + 7, '"') : 0;
	if (!given)
		return 0;
	for (int i = 0; i < 64; i++)
		if (given[1 + i] != token[i])
			return 0;
	return given[65] == '"';
}

/* {"split": {"apfs_bytes": N, "revision": "…", "replacing": […]}}: Data
 * becomes N bytes and the rest behind it one Linux partition; N of the
 * whole room gives everything back. The work runs in its own process. */
static const char *split_start(const char *line)
{
	static char size[24];
	const char *bytes = strstr(line, "\"apfs_bytes\""), *given = strstr(line, "\"revision\"");
	struct volume data;
	uint64_t chunk = chunk_bytes(0);
	static char scrap[8192];
	if (sh->status == 1)
		return "A split is running.";
	if (!layout_json(scrap, sizeof scrap) || read_volume(DATA, &data) || !chunk)
		return "The storage can't be read.";
	given = given ? strchr(given + 10, '"') : 0;
	if (!given || strncmp(given + 1, revision, strlen(revision)) || given[1 + strlen(revision)] != '"')
		return "Storage changed.";
	bytes = bytes ? strchr(bytes, ':') : 0;
	uint64_t asked = bytes ? strtoull(bytes + 1, 0, 10) : 0;
	const uint8_t *entry2 = entry(1);
	uint64_t first = le64(entry2 + 32), end = le64(entry2 + 40);
	uint32_t behind = 0;
	for (uint32_t i = 2; i < table.entry_count; i++) {
		if (entry_used(i)) {
			behind++;
			if (le64(entry(i) + 40) > end)
				end = le64(entry(i) + 40);
		}
	}
	uint64_t room = (end - first + 1) << table.block_shift;
	uint64_t least = data.used_bytes + (data.used_bytes >> 3) + (256u << 20);
	if (!asked || asked > room || asked < least)
		return "iOS cannot be resized to that size.";
	/* The last chunk of the room need not be whole: within it means all. */
	int all = asked + chunk > room;
	asked = (asked + chunk - 1) & ~(chunk - 1);
	snprintf(size, sizeof size, "%llu", (unsigned long long)asked);
	sh->status = 1;
	sh->percent = 0;
	sh->before = data.bytes;
	sh->target = all ? room : asked;
	pid_t child = fork();
	if (child < 0) {
		sh->status = 0;
		return "The work could not be started.";
	}
	if (child == 0) {
		int done = 0;
		/* Partitions behind Data go back first: one Linux partition is
		 * then made anew behind the Data asked for. */
		if (behind)
			done = resize_as("all", 1);
		if (!done && !all)
			done = resize_as(size, 1);
		sh->status = done ? 3 : 2;
		_exit(0);
	}
#ifdef HOST_TEST
	waitpid(child, 0, 0);
#endif
	return 0;
}

static void serve(int fd, int to)
{
	static char line[4096], out[2 * KEPT_MOST + 4096];
	size_t length = 0;
	int allowed = 0;
	for (;;) {
		char *end = memchr(line, '\n', length);
		if (!end) {
			ssize_t got = length < sizeof line ? read(fd, line + length, sizeof line - length) : 0;
			if (got <= 0)
				return;
			length += got;
			continue;
		}
		*end = 0;
		const char *name = strchr(line, '"');
		name = name ? name + 1 : "";
		size_t n = 0;
		int hello = !strncmp(name, "hello\"", 6);
		if (hello)
			allowed = token_fits(line);
		if (hello || !strncmp(name, "status\"", 7)) {
			/* The computer says hello first, with its key: only with the
			 * right one does a later request change the storage. */
			char id[32] = "", machine[32] = "unknown";
			size_t room = sizeof machine;
#ifndef HOST_TEST
			ecid_text(id, sizeof id);
#endif
			sysctlbyname("hw.machine", machine, &room, 0, 0);
			n = snprintf(out, sizeof out, "{\"ok\":{%s\"ramdisk\":true,\"ecid\":\"%s\",\"machine\":\"%s\",\"operation\":{}}}\n",
			             hello ? "\"protocol\":1," : "", id, machine);
		} else if (!strncmp(name, "snapshot\"", 9)) {
			n = snprintf(out, sizeof out, "{\"ok\":{\"layout\":");
			size_t layout = layout_json(out + n, sizeof out - n - 2048);
			if (layout) {
				n += layout;
				n += snprintf(out + n, sizeof out - n, ",\"operation\":");
				n += operation_json(out + n, sizeof out - n);
				n += snprintf(out + n, sizeof out - n, "}}\n");
			} else {
				n = snprintf(out, sizeof out, "{\"error\":{\"message\":\"The storage can't be read.\"}}\n");
			}
		} else if (!strncmp(name, "split\"", 6)) {
			const char *why = allowed ? split_start(line) : "This computer did not start the ramdisk.";
			n = why ? snprintf(out, sizeof out, "{\"error\":{\"message\":\"%s\"}}\n", why) : snprintf(out, sizeof out, "{\"ok\":{}}\n");
		} else if (!strncmp(name, "ping\"", 5)) {
			n = snprintf(out, sizeof out, "{\"ok\":{}}\n");
		} else if (!strncmp(name, "log\"", 4)) {
			n = snprintf(out, sizeof out, "{\"ok\":{\"text\":\"");
			for (size_t i = 0; i < kept_bytes; i++) {
				unsigned char c = kept[i];
				if (c == '\n') {
					out[n++] = '\\';
					out[n++] = 'n';
				} else if (c == '"' || c == '\\') {
					out[n++] = '\\';
					out[n++] = c;
				} else if (c >= 0x20 && c < 0x7f) {
					out[n++] = c;
				}
			}
			n += snprintf(out + n, sizeof out - n, "\"}}\n");
		} else if (!strncmp(name, "restart\"", 8) && sh->status == 1) {
			n = snprintf(out, sizeof out, "{\"error\":{\"message\":\"A split is running.\"}}\n");
		} else if (!strncmp(name, "restart\"", 8)) {
			send_all(to, "{\"ok\":{}}\n", 10);
			say("restarting (asked over the cable)");
#ifdef HOST_TEST
			exit(0);
#else
			sync();
			reboot(0);
#endif
		} else {
			n = snprintf(out, sizeof out, "{\"error\":{\"message\":\"This ramdisk does not know that request.\"}}\n");
		}
		send_all(to, out, n);
		length -= end + 1 - line;
		memmove(line, end + 1, length);
	}
}

#ifndef HOST_TEST
static void serve_computer(void)
{
	loopback_up();
	usb_up();
	int s = socket(AF_INET, SOCK_STREAM, 0), one = 1;
	setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
	struct sockaddr_in a;
	memset(&a, 0, sizeof a);
	a.sin_len = sizeof a;
	a.sin_family = AF_INET;
	a.sin_port = htons(1082);
	a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	int bound = bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 8);
	say("port 1082 for the computer: %s", bound ? strerror(errno) : "listening");
	for (;;) {
		int c = bound ? -1 : accept(s, 0, 0);
		/* Those that have hung up. */
		while (waitpid(-1, 0, WNOHANG) > 0)
			;
		if (c < 0) {
			sleep(bound ? 60 : 1);
			continue;
		}
		/* Each connection by itself: the computer keeps one open and asks
		 * on a second one whether this is the ramdisk, and one that waited
		 * its turn behind the first was taken for iOS (iPhone 4s,
		 * 2027-01-01). What a resize is doing is in shared memory. */
		pid_t child = fork();
		if (child == 0) {
			close(s);
			serve(c, c);
			_exit(0);
		}
		if (child < 0)
			serve(c, c);
		close(c);
	}
}
#endif

static void leave(int ran)
{
#ifdef HOST_TEST
	if (getenv("ORCHARD_TEST_SERVE"))
		serve(0, 1);
	exit(ran ? 0 : 1);
#else
	/* Never restart by itself: the screen is the only report on a device
	 * without USB here, and it has to stay until it is read. */
	if (ran)
		sync();
	say("hold Home and Power to leave");
	serve_computer();
#endif
}

int main(void)
{
	void *memory = mmap(0, sizeof *sh, PROT_READ | PROT_WRITE, MAP_ANON | MAP_SHARED, -1, 0);
	if (memory != MAP_FAILED)
		sh = memory;
#ifndef HOST_TEST
	int console = open("/dev/console", O_WRONLY);
	if (console >= 0)
		screen = console;
	/* The flash driver publishes the disks after launchd has started us. */
	for (int i = 0; i < 30 && access(DATA_BLOCK, F_OK); i++)
		sleep(1);
#endif
	read_bootargs();
	read_token();
	const char *asked = argument("orchard-data"), *with_table = argument("orchard-table");
	say("32-bit resize; %s", asked ? "changing Data" : "report only, nothing is changed");
	report();
	if (!asked) {
		try_mount();
		leave(0);
	}

	int done = resize_as(asked, !(with_table && with_table[0] == '0'));
	if (done > 0)
		leave(0);
	if (!mount_data(0)) {
		keep_log();
		unmount_data();
	}
	leave(1);
	return 0;
}

