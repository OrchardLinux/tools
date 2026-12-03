// orchard-ramdisk: the installer's companion protocol (companion/PROTOCOL.md)
// from inside Apple's restore ramdisk, booted by `orchard run --apple-ramdisk`.
//
// It takes the place of the ramdisk's PurpleReverseProxy: launchd starts it
// when the computer connects to the ramdisk's port 1082 over usbmux and hands
// it that listening socket. The token the installer proves is written after
// the program in the same file (ORCHARD-TOKEN=<64 hex>), outside its
// signature.
//
// `snapshot` reports the disk layout as resize-apfs's engine does (GPT and
// the APFS container's newest checkpoint, read from /dev/rdisk0) and, the
// first time, prepares the environment and logs each step: every volume
// mounted read-only, the Secure Enclave started with the device's own
// firmware from Preboot, the volumes that needed it mounted again, and
// APFS's minimum container size. Nothing is written to the disk; `split` is
// refused in this build.
#include <CommonCrypto/CommonDigest.h>
#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <arpa/inet.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;
extern int launch_activate_socket(const char *name, int **fds, size_t *count);

// A test build on the Mac (ORCHARD_TEST) reads its token and disk from
// files and skips everything that would touch the Mac's own volumes.
#ifndef SELF
#define SELF "/usr/libexec/PurpleReverseProxy"
#endif
#ifndef DISK
#define DISK "/dev/rdisk0"
#endif
#define GET_BLOCK_SIZE _IOR('d', 24, uint32_t)
#define GET_BLOCK_COUNT _IOR('d', 25, uint64_t)
#define MAX_LINE (1 << 20)
#define LOG_MAX (64 << 10)

static const char APFS_TYPE[] = "7C3457EF-0000-11AA-AA11-00306543ECAC";
static const char LINUX_TYPE[] = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

// ---- log --------------------------------------------------------------

static char logbuf[LOG_MAX];
static size_t loglen;
static struct timespec started;

static void say(const char *fmt, ...) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    char line[1024];
    int n = snprintf(line, sizeof line, "[%7.3f] ", (now.tv_sec - started.tv_sec) + (now.tv_nsec - started.tv_nsec) / 1e9);
    va_list ap;
    va_start(ap, fmt);
    n += vsnprintf(line + n, sizeof line - n, fmt, ap);
    va_end(ap);
    if (n > (int)sizeof line - 2) n = sizeof line - 2;
    line[n++] = '\n';
    if (loglen + n > LOG_MAX) {  // keep the newest half
        memmove(logbuf, logbuf + LOG_MAX / 2, loglen - LOG_MAX / 2);
        loglen -= LOG_MAX / 2;
    }
    memcpy(logbuf + loglen, line, n);
    loglen += n;
    write(2, line, n);
}

// ---- JSON out ---------------------------------------------------------

typedef struct { char *p; size_t n, cap; } buf;

static void put(buf *b, const char *s, size_t n) {
    if (b->n + n + 1 > b->cap) {
        b->cap = (b->n + n + 1) * 2;
        b->p = realloc(b->p, b->cap);
    }
    memcpy(b->p + b->n, s, n);
    b->n += n;
    b->p[b->n] = 0;
}
static void puts_(buf *b, const char *s) { put(b, s, strlen(s)); }
static void putf(buf *b, const char *fmt, ...) {
    char tmp[512];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(tmp, sizeof tmp, fmt, ap);
    va_end(ap);
    put(b, tmp, n < (int)sizeof tmp ? n : sizeof tmp - 1);
}
static void putstr(buf *b, const char *s, size_t n) {
    puts_(b, "\"");
    for (size_t i = 0; i < n; i++) {
        unsigned char c = s[i];
        if (c == '"' || c == '\\') { char e[2] = {'\\', c}; put(b, e, 2); }
        else if (c == '\n') puts_(b, "\\n");
        else if (c < 0x20) putf(b, "\\u%04x", c);
        else put(b, (char *)&c, 1);
    }
    puts_(b, "\"");
}

// ---- JSON in (the few fields the requests carry) -------------------------

static const char *field(const char *line, const char *key) {
    char pat[64];
    snprintf(pat, sizeof pat, "\"%s\"", key);
    const char *p = strstr(line, pat);
    if (!p) return NULL;
    p += strlen(pat);
    while (*p == ' ' || *p == ':') p++;
    return p;
}
static int text(const char *line, const char *key, char *out, size_t max) {
    const char *p = field(line, key);
    if (!p || *p != '"') return -1;
    size_t n = 0;
    for (p++; *p && *p != '"' && n + 1 < max; p++) out[n++] = *p;
    out[n] = 0;
    return *p == '"' ? 0 : -1;
}
// The request's name: the first key of the object.
static int request(const char *line, char *out, size_t max) {
    const char *p = strchr(line, '"');
    if (!p) return -1;
    size_t n = 0;
    for (p++; *p && *p != '"' && n + 1 < max; p++) out[n++] = *p;
    out[n] = 0;
    return 0;
}

// ---- helpers ----------------------------------------------------------

static uint32_t le32(const uint8_t *p) { return p[0] | p[1] << 8 | p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t le64(const uint8_t *p) { return le32(p) | (uint64_t)le32(p + 4) << 32; }

static uint32_t crc32(const uint8_t *p, size_t n) {
    uint32_t c = 0xffffffff;
    while (n--) {
        c ^= *p++;
        for (int k = 0; k < 8; k++) c = c >> 1 ^ (0xedb88320 & -(c & 1));
    }
    return ~c;
}

// APFS object checksum: Fletcher-64 over everything after the first 8 bytes.
static int apfs_valid(const uint8_t *o, size_t size) {
    uint64_t a = 0, b = 0;
    for (size_t i = 8; i < size; i += 4) {
        a = (a + le32(o + i)) % 0xffffffff;
        b = (b + a) % 0xffffffff;
    }
    uint64_t ck = 0xffffffff - ((a + b) % 0xffffffff);
    uint64_t cb = 0xffffffff - ((a + ck) % 0xffffffff);
    return le64(o) == (cb << 32 | ck);
}

// GPT GUIDs are mixed-endian; APFS UUIDs are stored in order.
static void guid(const uint8_t *g, int mixed, char out[37]) {
    static const int order[16] = {3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15};
    char *o = out;
    for (int i = 0; i < 16; i++) {
        o += sprintf(o, "%02X", g[mixed ? order[i] : i]);
        if (i == 3 || i == 5 || i == 7 || i == 9) *o++ = '-';
    }
    *o = 0;
}

static int readat(int fd, void *dst, size_t n, uint64_t at) {
    return pread(fd, dst, n, (off_t)at) == (ssize_t)n ? 0 : -1;
}

// Runs a program, logging its output; the exit status, or -1.
static int run(const char *const argv[], int seconds) {
    int pipefd[2];
    if (pipe(pipefd)) return -1;
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, pipefd[1], 1);
    posix_spawn_file_actions_adddup2(&fa, pipefd[1], 2);
    posix_spawn_file_actions_addclose(&fa, pipefd[0]);
    pid_t pid;
    int err = posix_spawn(&pid, argv[0], &fa, NULL, (char *const *)argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    close(pipefd[1]);
    if (err) {
        close(pipefd[0]);
        say("  %s: cannot start: %s", argv[0], strerror(err));
        return -1;
    }
    fcntl(pipefd[0], F_SETFL, O_NONBLOCK);
    char out[4096];
    size_t len = 0;
    int status = -1;
    for (int ticks = 0;; ticks++) {
        ssize_t r;
        while ((r = read(pipefd[0], out + len, sizeof out - 1 - len)) > 0) len += r;
        pid_t done = waitpid(pid, &status, WNOHANG);
        if (done == pid) break;
        if (ticks > seconds * 10) {
            kill(pid, SIGKILL);
            waitpid(pid, &status, 0);
            say("  %s: killed after %d s", argv[0], seconds);
            status = -1;
            break;
        }
        usleep(100000);
    }
    ssize_t r;
    while ((r = read(pipefd[0], out + len, sizeof out - 1 - len)) > 0) len += r;
    close(pipefd[0]);
    out[len] = 0;
    for (char *line = strtok(out, "\n"); line; line = strtok(NULL, "\n")) say("  | %s", line);
    if (status != -1) status = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    return status;
}

// ---- device identity ----------------------------------------------------

static void ecid(char *out, size_t max) {
    out[0] = 0;
    io_registry_entry_t chosen = IORegistryEntryFromPath(MACH_PORT_NULL, "IODeviceTree:/chosen");
    if (!chosen) return;
    CFTypeRef v = IORegistryEntryCreateCFProperty(chosen, CFSTR("unique-chip-id"), kCFAllocatorDefault, 0);
    if (v && CFGetTypeID(v) == CFDataGetTypeID() && CFDataGetLength(v) >= 8) {
        uint64_t id = le64(CFDataGetBytePtr(v));
        snprintf(out, max, "%llx", (unsigned long long)id);
    }
    if (v) CFRelease(v);
    IOObjectRelease(chosen);
}

static void machine(char *out, size_t max) {
    size_t n = max;
    if (sysctlbyname("hw.machine", out, &n, NULL, 0)) snprintf(out, max, "unknown");
}

// ---- layout -------------------------------------------------------------

typedef struct {
    char id[37], type[37], name[80];
    int64_t first, last;
    int index;  // GPT slot + 1: <disk>s<index>
} part;

typedef struct {
    uint32_t sector;
    uint64_t blocks, first_usable, last_usable;
    char disk_id[37], container_id[37], revision[37];
    part parts[128];
    int count, apfs;  // apfs: index into parts, or -1
    int64_t capacity, allocated, minimum;
    char issue[256];
} layout;

// The newest complete checkpoint's capacity and allocated bytes, as
// resize-apfs's APFSMetadata reads them. 0 on success.
static int apfs_metadata(int fd, uint64_t base, uint64_t part_bytes, layout *l) {
    static uint8_t first[65536];
    if (readat(fd, first, 4096, base) || memcmp(first + 32, "NXSB", 4)) return -1;
    uint32_t block = le32(first + 36);
    if (block < 4096 || block > 65536 || (block & (block - 1))) return -1;
    if (block > 4096 && readat(fd, first, block, base)) return -1;
    if (!apfs_valid(first, block)) return -1;
    guid(first + 72, 0, l->container_id);
    uint32_t descriptors = le32(first + 104);
    uint64_t ring_base = le64(first + 112);
    if ((descriptors & 0x80000000) || !descriptors || descriptors > 8192 || !ring_base ||
        ring_base > part_bytes / block - descriptors) return -1;
    uint8_t *ring = malloc((size_t)descriptors * block);
    if (!ring || readat(fd, ring, (size_t)descriptors * block, base + ring_base * block)) { free(ring); return -1; }
    int found = -1;
    uint64_t best = 0;
    // Candidates: the first superblock and every valid one in the ring, newest first.
    static const uint8_t *candidates[8193];
    int nc = 0;
    candidates[nc++] = first;
    for (uint32_t i = 0; i < descriptors; i++) {
        const uint8_t *o = ring + (size_t)i * block;
        if (apfs_valid(o, block) && !memcmp(o + 32, "NXSB", 4) && !memcmp(o + 72, first + 72, 16)) candidates[nc++] = o;
    }
    for (;;) {
        const uint8_t *c = NULL;
        uint64_t cx = 0;
        for (int i = 0; i < nc; i++)
            if (candidates[i] && le64(candidates[i] + 16) > cx && (best == 0 || le64(candidates[i] + 16) < best)) { c = candidates[i]; cx = le64(c + 16); }
        if (!c) break;
        best = cx;
        uint64_t count = le64(c + 40), spaceman = le64(c + 152);
        if (le32(c + 36) != block || !count || count > part_bytes / block || !spaceman) continue;
        uint64_t address = 0;
        int addresses = 0, last_map = 0;
        for (uint32_t i = 0; i < descriptors; i++) {
            const uint8_t *m = ring + (size_t)i * block;
            if (!apfs_valid(m, block) || (le32(m + 24) & 0xffff) != 12 || le64(m + 16) != cx) continue;
            if (le32(m + 32) & 1) last_map = 1;
            uint32_t entries = le32(m + 36);
            if (entries > (block - 40) / 40) continue;
            for (uint32_t e = 0; e < entries; e++) {
                const uint8_t *at = m + 40 + e * 40;
                if (le64(at + 24) == spaceman && (le32(at) & 0xffff) == 5 && le32(at + 8) == block) {
                    if (!addresses || le64(at + 32) != address) addresses++;
                    address = le64(at + 32);
                }
            }
        }
        if (!last_map || addresses != 1 || address >= count) continue;
        static uint8_t sm[65536];
        if (readat(fd, sm, block, base + address * block) || !apfs_valid(sm, block) || le64(sm + 8) != spaceman ||
            le64(sm + 16) != cx || (le32(sm + 24) & 0xffff) != 5 || le32(sm + 32) != block ||
            le64(sm + 48) != count || le64(sm + 72) > count) continue;
        l->capacity = (int64_t)(block * count);
        l->allocated = (int64_t)((count - le64(sm + 72)) * block);
        found = 0;
        break;
    }
    free(ring);
    return found;
}

static int minimum_size(const char *bsd, int64_t *bytes) {
    void *apfs = dlopen("/System/Library/PrivateFrameworks/APFS.framework/APFS", RTLD_LOCAL | RTLD_LAZY);
    if (!apfs) { say("APFS.framework: %s", dlerror()); return ENOTSUP; }
    int (*fn)(const char *, intptr_t *) = (int (*)(const char *, intptr_t *))dlsym(apfs, "APFSContainerGetMinimalSize");
    intptr_t result = 0;
    int status = fn ? fn(bsd, &result) : ENOSYS;
    if (!status && result > 0) *bytes = result;
    else if (!status) status = EINVAL;
    dlclose(apfs);
    return status;
}

// The whole disk with a GPT: the device's storage. In the restore ramdisk
// that need not be disk0 (the ramdisk itself is a disk too), so the first
// time every /dev/rdiskN is looked at and logged.
static char disk[16] = "disk0";

#ifndef ORCHARD_TEST
// Every disk the kernel publishes (IOMedia), as the I/O registry has it.
static void list_media(void) {
    io_iterator_t it = 0;
    if (IOServiceGetMatchingServices(MACH_PORT_NULL, IOServiceMatching("IOMedia"), &it)) { say("IOMedia: cannot list"); return; }
    io_object_t m;
    int n = 0;
    while ((m = IOIteratorNext(it))) {
        char bsd[32] = "?", content[96] = "";
        long long size = -1;
        int whole = -1;
        CFTypeRef v = IORegistryEntryCreateCFProperty(m, CFSTR("BSD Name"), kCFAllocatorDefault, 0);
        if (v && CFGetTypeID(v) == CFStringGetTypeID()) CFStringGetCString(v, bsd, sizeof bsd, kCFStringEncodingUTF8);
        if (v) CFRelease(v);
        v = IORegistryEntryCreateCFProperty(m, CFSTR("Content"), kCFAllocatorDefault, 0);
        if (v && CFGetTypeID(v) == CFStringGetTypeID()) CFStringGetCString(v, content, sizeof content, kCFStringEncodingUTF8);
        if (v) CFRelease(v);
        v = IORegistryEntryCreateCFProperty(m, CFSTR("Size"), kCFAllocatorDefault, 0);
        if (v && CFGetTypeID(v) == CFNumberGetTypeID()) CFNumberGetValue(v, kCFNumberLongLongType, &size);
        if (v) CFRelease(v);
        v = IORegistryEntryCreateCFProperty(m, CFSTR("Whole"), kCFAllocatorDefault, 0);
        if (v && CFGetTypeID(v) == CFBooleanGetTypeID()) whole = CFBooleanGetValue(v);
        if (v) CFRelease(v);
        io_name_t cls = "", parent_cls = "";
        IOObjectGetClass(m, cls);
        io_registry_entry_t parent = 0;
        if (!IORegistryEntryGetParentEntry(m, kIOServicePlane, &parent)) { IOObjectGetClass(parent, parent_cls); IOObjectRelease(parent); }
        say("IOMedia %s: %s, %lld bytes, whole %d, content \"%s\", under %s", bsd, cls, size, whole, content, parent_cls);
        IOObjectRelease(m);
        n++;
    }
    IOObjectRelease(it);
    if (!n) say("IOMedia: none");
}

static void find_disk(void) {
    static int looked;
    if (looked) return;
    looked = 1;
    int chosen = -1;
    // The storage may come up after the program starts: look for up to 30 s.
    for (int attempt = 0; attempt < 16 && chosen < 0; attempt++) {
        if (attempt) sleep(2);
        if (attempt == 0 || attempt == 15) list_media();
        for (int n = 0; n < 10; n++) {
            char path[24];
            snprintf(path, sizeof path, "/dev/rdisk%d", n);
            int fd = open(path, O_RDONLY);
            if (fd < 0) { if (errno != ENOENT) say("%s: %s", path, strerror(errno)); continue; }
            uint32_t sector = 0;
            uint64_t blocks = 0;
            int e1 = ioctl(fd, GET_BLOCK_SIZE, &sector) ? errno : 0;
            int e2 = ioctl(fd, GET_BLOCK_COUNT, &blocks) ? errno : 0;
            static uint8_t head[2 * 65536] __attribute__((aligned(16384)));
            int gpt = 0, e3 = 0;
            char first[40] = "";
            if (sector >= 512 && sector <= 65536) {
                if (readat(fd, head, 2 * sector, 0)) e3 = errno ? errno : EIO;
                else {
                    gpt = !memcmp(head + sector, "EFI PART", 8);
                    for (int i = 0; i < 16; i++) snprintf(first + 2 * i, 3, "%02x", head[32 + i]);
                }
            }
            close(fd);
            if (attempt == 0 || attempt == 15 || gpt)
                say("%s: %u-byte sectors (%s), %llu blocks (%s), read %s, %s, bytes 32..48 %s", path, sector,
                    e1 ? strerror(e1) : "ok", (unsigned long long)blocks, e2 ? strerror(e2) : "ok", e3 ? strerror(e3) : "ok",
                    gpt ? "GPT" : "no GPT", first);
            if (gpt && chosen < 0) chosen = n;
        }
    }
    if (chosen >= 0) snprintf(disk, sizeof disk, "disk%d", chosen);
    say("the storage: /dev/%s%s", disk, chosen < 0 ? " (no disk has a GPT after 30 s)" : "");
}
#endif

static int inspect(layout *l, int query_minimum) {
    memset(l, 0, sizeof *l);
    l->apfs = -1;
    l->minimum = -1;
#ifdef ORCHARD_TEST
    const char *path = DISK;
#else
    find_disk();
    char path[24];
    snprintf(path, sizeof path, "/dev/r%s", disk);
#endif
    int fd = open(path, O_RDONLY);
    if (fd < 0) { snprintf(l->issue, sizeof l->issue, "%s: %s", path, strerror(errno)); return -1; }
#ifdef ORCHARD_TEST
    struct stat st;
    fstat(fd, &st);
    l->sector = 512;
    l->blocks = st.st_size / 512;
    if (0) {
#else
    if (ioctl(fd, GET_BLOCK_SIZE, &l->sector) || ioctl(fd, GET_BLOCK_COUNT, &l->blocks) || l->sector < 512 || l->sector > 65536) {
#endif
        snprintf(l->issue, sizeof l->issue, "cannot read the disk's geometry");
        close(fd);
        return -1;
    }
    static uint8_t header[65536];
    if (readat(fd, header, l->sector, l->sector) || memcmp(header, "EFI PART", 8)) {
        snprintf(l->issue, sizeof l->issue, "no GPT header at LBA 1 of %s", path);
        close(fd);
        return -1;
    }
    uint32_t hsize = le32(header + 12), hcrc = le32(header + 16);
    uint8_t h[512];
    if (hsize < 92 || hsize > sizeof h) { snprintf(l->issue, sizeof l->issue, "unsupported GPT header size"); close(fd); return -1; }
    memcpy(h, header, hsize);
    memset(h + 16, 0, 4);
    if (crc32(h, hsize) != hcrc) { snprintf(l->issue, sizeof l->issue, "GPT header checksum does not match"); close(fd); return -1; }
    l->first_usable = le64(header + 40);
    l->last_usable = le64(header + 48);
    guid(header + 56, 1, l->disk_id);
    uint64_t table_lba = le64(header + 72);
    uint32_t entries = le32(header + 80), esize = le32(header + 84);
    if (esize != 128 || entries > 128) { snprintf(l->issue, sizeof l->issue, "unsupported GPT table"); close(fd); return -1; }
    static uint8_t table[128 * 128];
    if (readat(fd, table, (size_t)entries * esize, table_lba * l->sector) || crc32(table, (size_t)entries * esize) != le32(header + 88)) {
        snprintf(l->issue, sizeof l->issue, "GPT table checksum does not match");
        close(fd);
        return -1;
    }
    for (uint32_t i = 0; i < entries; i++) {
        const uint8_t *e = table + i * 128;
        int empty = 1;
        for (int k = 0; k < 16; k++) if (e[k]) empty = 0;
        if (empty) continue;
        part *p = &l->parts[l->count++];
        guid(e, 1, p->type);
        guid(e + 16, 1, p->id);
        p->first = (int64_t)le64(e + 32);
        p->last = (int64_t)le64(e + 40);
        p->index = (int)i + 1;
        size_t n = 0;
        for (int k = 56; k < 128 && n + 1 < sizeof p->name; k += 2) {  // UTF-16LE, ASCII kept
            uint16_t w = e[k] | e[k + 1] << 8;
            if (!w) break;
            p->name[n++] = w < 0x80 ? (char)w : '?';
        }
        p->name[n] = 0;
        if (!strcmp(p->type, APFS_TYPE)) {
            if (l->apfs >= 0) { snprintf(l->issue, sizeof l->issue, "more than one APFS container on disk0"); close(fd); return -1; }
            l->apfs = l->count - 1;
        }
    }
    if (l->apfs < 0) { snprintf(l->issue, sizeof l->issue, "no APFS container on disk0"); close(fd); return -1; }
    part *a = &l->parts[l->apfs];
    if (apfs_metadata(fd, (uint64_t)a->first * l->sector, (uint64_t)(a->last - a->first + 1) * l->sector, l)) {
        snprintf(l->issue, sizeof l->issue, "Could not establish a complete, checksummed APFS checkpoint.");
        close(fd);
        return -1;
    }
    // The revision names exactly this GPT and container.
    CC_SHA256_CTX ctx;
    CC_SHA256_Init(&ctx);
    CC_SHA256_Update(&ctx, header, hsize);
    CC_SHA256_Update(&ctx, table, entries * esize);
    char tail[96];
    int tn = snprintf(tail, sizeof tail, "%s:%lld", l->container_id, (long long)l->capacity);
    CC_SHA256_Update(&ctx, tail, tn);
    uint8_t digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256_Final(digest, &ctx);
    guid(digest, 1, l->revision);
    close(fd);
#ifdef ORCHARD_TEST
    query_minimum = 0;
#endif
    if (query_minimum) {
        char bsd[16];
        snprintf(bsd, sizeof bsd, "%ss%d", disk, a->index);
        int64_t bytes = 0;
        int status = minimum_size(bsd, &bytes);
        if (status) say("APFS minimum size of %s: error %d (%s)", bsd, status, strerror(status));
        else {
            say("APFS minimum size of %s: %lld bytes", bsd, (long long)bytes);
            if (bytes >= l->allocated && bytes <= l->capacity && bytes % 4096 == 0) l->minimum = bytes;
        }
    }
    return 0;
}

static void layout_json(buf *b, const layout *l, const char *dev) {
    putf(b, "{\"revision\":\"%s\",\"diskID\":\"%s\",\"diskName\":\"%s\",\"deviceName\":", l->revision, l->disk_id, disk);
    putstr(b, dev, strlen(dev));
    putf(b, ",\"sectorSize\":%u,\"totalBlocks\":%llu,\"firstUsableLBA\":%llu,\"lastUsableLBA\":%llu,\"partitions\":[",
         l->sector, (unsigned long long)l->blocks, (unsigned long long)l->first_usable, (unsigned long long)l->last_usable);
    for (int i = 0; i < l->count; i++) {
        const part *p = &l->parts[i];
        int apfs = !strcmp(p->type, APFS_TYPE), linux_ = !strcmp(p->type, LINUX_TYPE);
        putf(b, "%s{\"id\":\"%s\",\"name\":", i ? "," : "", p->id);
        putstr(b, p->name, strlen(p->name));
        putf(b, ",\"bsdName\":\"%ss%d\",\"kind\":\"%s\",\"firstLBA\":%lld,\"lastLBA\":%lld,\"typeGUID\":\"%s\",\"contents\":\"%s\"}",
             disk, p->index, apfs ? "apfs" : linux_ ? "linux" : "other", (long long)p->first, (long long)p->last, p->type,
             apfs ? "APFS" : "Not inspected");
    }
    putf(b, "],\"containerID\":\"%s\",\"backingPartitionID\":\"%s\",\"containerBytes\":%lld,\"allocatedBytes\":%lld,"
            "\"minimumContainerBytes\":",
         l->container_id, l->parts[l->apfs].id, (long long)l->capacity, (long long)l->allocated);
    if (l->minimum > 0) putf(b, "%lld", (long long)l->minimum);
    else puts_(b, "null");
    puts_(b, ",\"growthSupported\":false,\"issue\":null}");
}

// ---- preparing the environment -------------------------------------------

typedef struct {
    char dev[32], mnt[16];
    int mounted;
} volume;

static volume volumes[12];
static int nvolumes, prepared;
static char sep_firmware[512], sep_result[128] = "not tried", data_result[128] = "not tried";

static int mount_ro(volume *v) {
    const char *argv[] = {"/sbin/mount_apfs", "-o", "ro", v->dev, v->mnt, NULL};
    int status = run(argv, 60);
    v->mounted = status == 0;
    say("mount %s on %s read-only: %s", v->dev, v->mnt, v->mounted ? "mounted" : "failed");
    if (v->mounted) {
        DIR *d = opendir(v->mnt);
        char names[256] = "";
        struct dirent *e;
        int n = 0;
        while (d && (e = readdir(d)) && n < 10) {
            if (e->d_name[0] == '.') continue;
            strlcat(names, n++ ? ", " : "", sizeof names);
            strlcat(names, e->d_name, sizeof names);
        }
        if (d) closedir(d);
        say("  contains: %s", names);
    }
    return v->mounted;
}

// The device's own Secure Enclave firmware, as iOS keeps it on Preboot:
// <boot uuid>/usr/standalone/firmware/sep-firmware.img4.
static void find_sep(const volume *v) {
    DIR *d = opendir(v->mnt);
    struct dirent *e;
    while (d && (e = readdir(d))) {
        if (e->d_name[0] == '.') continue;
        char path[512];
        snprintf(path, sizeof path, "%s/%s/usr/standalone/firmware/sep-firmware.img4", v->mnt, e->d_name);
        struct stat st;
        if (!stat(path, &st)) {
            say("Secure Enclave firmware: %s (%lld bytes)", path, (long long)st.st_size);
            if (!sep_firmware[0]) strlcpy(sep_firmware, path, sizeof sep_firmware);
        }
    }
    if (d) closedir(d);
}

static void prepare(int part_index) {
#ifdef ORCHARD_TEST
    (void)part_index;
    return;
#endif
    if (prepared) return;
    prepared = 1;
    say("Preparing: volumes read-only, the Secure Enclave, the data volume");
    for (int s = 1; s <= 11 && nvolumes < 11; s++) {
        volume *v = &volumes[nvolumes];
        snprintf(v->dev, sizeof v->dev, "/dev/%ss%ds%d", disk, part_index, s);
        struct stat st;
        if (stat(v->dev, &st)) continue;
        snprintf(v->mnt, sizeof v->mnt, "/mnt%d", nvolumes + 1);
        nvolumes++;
        if (mount_ro(v)) find_sep(v);
    }
    if (!sep_firmware[0]) {
        snprintf(sep_result, sizeof sep_result, "no Secure Enclave firmware found on any volume");
        say("%s", sep_result);
    } else {
        const char *argv[] = {"/usr/libexec/seputil", "--load", sep_firmware, NULL};
        int status = run(argv, 60);
        snprintf(sep_result, sizeof sep_result, "seputil --load exited with %d", status);
        say("%s", sep_result);
    }
    int retried = 0, mounted = 0;
    for (int i = 0; i < nvolumes; i++) {
        if (volumes[i].mounted) continue;
        retried++;
        if (mount_ro(&volumes[i])) mounted++;
    }
    snprintf(data_result, sizeof data_result, "%d of %d volumes that needed the Secure Enclave mounted after it", mounted, retried);
    say("%s", data_result);
}

// ---- the protocol -------------------------------------------------------

static char token[65];

static void read_token(void) {
    int fd = open(SELF, O_RDONLY);
    if (fd < 0) return;
    static char file[256 << 10];
    ssize_t n = read(fd, file, sizeof file);
    close(fd);
    const char mark[] = "ORCHARD-TOKEN=";
    for (ssize_t i = 0; n > 0 && i + (ssize_t)sizeof mark - 1 + 64 <= n; i++) {
        if (!memcmp(file + i, mark, sizeof mark - 1)) {
            memcpy(token, file + i + sizeof mark - 1, 64);
            token[64] = 0;
        }
    }
}

static void answer(int fd, buf *b) {
    puts_(b, "\n");
    for (size_t off = 0; off < b->n;) {
        ssize_t w = write(fd, b->p + off, b->n - off);
        if (w <= 0) return;
        off += w;
    }
}

static void fail(int fd, const char *message) {
    buf b = {0};
    puts_(&b, "{\"error\":{\"message\":");
    putstr(&b, message, strlen(message));
    puts_(&b, "}}");
    answer(fd, &b);
    free(b.p);
}

static void serve(int fd) {
    static char line[MAX_LINE];
    size_t len = 0;
    int hello = 0;
    for (;;) {
        char *nl = memchr(line, '\n', len);
        if (!nl) {
            if (len == sizeof line) return;
            ssize_t r = read(fd, line + len, sizeof line - len);
            if (r <= 0) return;
            len += r;
            continue;
        }
        *nl = 0;
        char name[32] = "";
        request(line, name, sizeof name);
        buf b = {0};
        if (!hello) {
            char given[80] = "";
            if (strcmp(name, "hello") || text(line, "token", given, sizeof given) || !token[0] || strcmp(given, token)) {
                say("refused a connection without the right hello");
                return;
            }
            hello = 1;
            char id[32], dev[32];
            ecid(id, sizeof id);
            machine(dev, sizeof dev);
            putf(&b, "{\"ok\":{\"protocol\":1,\"ecid\":\"%s\",\"machine\":\"%s\"}}", id, dev);
            say("hello from the computer (%s, ecid %s)", dev, id);
            answer(fd, &b);
        } else if (!strcmp(name, "ping")) {
            puts_(&b, "{\"ok\":{}}");
            answer(fd, &b);
        } else if (!strcmp(name, "log")) {
            puts_(&b, "{\"ok\":{\"text\":");
            putstr(&b, logbuf, loglen);
            puts_(&b, "}}");
            answer(fd, &b);
        } else if (!strcmp(name, "snapshot")) {
            static layout l;
            if (inspect(&l, 0) == 0) {
                prepare(l.parts[l.apfs].index);
                inspect(&l, 1);
            }
            if (l.issue[0]) {
                say("layout: %s", l.issue);
                fail(fd, l.issue);
            } else {
                char dev[32];
                machine(dev, sizeof dev);
                puts_(&b, "{\"ok\":{\"layout\":");
                layout_json(&b, &l, dev);
                puts_(&b, ",\"operation\":null,\"ramdisk\":{\"sep\":");
                putstr(&b, sep_result, strlen(sep_result));
                puts_(&b, ",\"volumes\":");
                putstr(&b, data_result, strlen(data_result));
                puts_(&b, "}}}");
                answer(fd, &b);
            }
        } else if (!strcmp(name, "split")) {
            fail(fd, "Resizing from the restore ramdisk is not in this build yet; the layout and checks are.");
        } else if (!strcmp(name, "restart")) {
            puts_(&b, "{\"ok\":{}}");
            answer(fd, &b);
            say("restarting");
            sync();
            reboot(0);
        } else {
            fail(fd, "unknown request");
        }
        free(b.p);
        len -= (size_t)(nl + 1 - line);
        memmove(line, nl + 1, len);
    }
}

int main(void) {
    clock_gettime(CLOCK_MONOTONIC, &started);
    signal(SIGPIPE, SIG_IGN);
    read_token();
    say("orchard-ramdisk started%s", token[0] ? "" : " without a token: every connection is refused");
    int *fds = NULL;
    size_t count = 0;
    int err = launch_activate_socket("ctrl", &fds, &count);
    if (err || !count) {
        // Started by hand: listen on the same port.
        say("no socket from launchd (%d); listening on 127.0.0.1:1082", err);
        int s = socket(AF_INET, SOCK_STREAM, 0);
        int one = 1;
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
        struct sockaddr_in a = {.sin_len = sizeof a, .sin_family = AF_INET, .sin_port = htons(1082)};
        a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        if (bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 1)) return 1;
        fds = malloc(sizeof *fds);
        fds[0] = s;
        count = 1;
    }
    for (;;) {
        fd_set set;
        FD_ZERO(&set);
        int top = 0;
        for (size_t i = 0; i < count; i++) {
            FD_SET(fds[i], &set);
            if (fds[i] > top) top = fds[i];
        }
        if (select(top + 1, &set, NULL, NULL, NULL) < 0) continue;
        for (size_t i = 0; i < count; i++) {
            if (!FD_ISSET(fds[i], &set)) continue;
            int c = accept(fds[i], NULL, NULL);
            if (c < 0) continue;
            serve(c);
            close(c);
        }
    }
}
