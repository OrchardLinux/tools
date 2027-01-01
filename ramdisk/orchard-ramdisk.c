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
// the APFS container's newest checkpoint, read from the storage) with APFS's
// minimum container size. `prepare` mounts every volume read-only, starts
// the Secure Enclave with the device's own firmware from Preboot and mounts
// again what needed it, logging each step. `exec`, `put` and `get` run
// programs and move files (into /mnt10, a folder in RAM), for
// `orchard ramdisk-shell`. Nothing is written to the disk by the program
// itself; `split` is refused in this build.
#include <CommonCrypto/CommonDigest.h>
#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <arpa/inet.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <net/if.h>
#include <netinet/in.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/select.h>
#include <sys/attr.h>
#include <sys/snapshot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <termios.h>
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
#define SYNCHRONIZE_CACHE _IO('d', 22)  // DKIOCSYNCHRONIZECACHE
#define MAX_LINE (4 << 20)
#define LOG_MAX (64 << 10)

// As the first process (see first_process below) the root is the installed
// iOS system volume, read-only, and everything of ours is under /cores.
static const char *base = "";
static const char *self_path = SELF;
static char log_path[64] = "/mnt10/orchard.log", ram_bin[64] = "/mnt10/bin", ram_dir[64] = "/mnt10", ram_toybox[64] = "/mnt10/bin/toybox";
// Why the folder in RAM takes no files (an errno), 0 when it does: every
// connection says it in its hello, since nothing works without the folder.
static int ram_refused;

static const char APFS_TYPE[] = "7C3457EF-0000-11AA-AA11-00306543ECAC";
// The Linux partition types, as resize-apfs counts them (Partition.isLinux;
// tools install_plan::is_linux): data, arm64 root, XBOOTLDR (the boot
// partition), home and swap. The split may only erase these.
static int is_linux(const char *type) {
    static const char *const types[] = {"0FC63DAF-8483-4772-8E79-3D69D8477DE4", "B921B045-1DF0-41C3-AF44-4C6F280D3FAE",
                                        "BC13C2FF-59E6-4262-A352-B275FD6F7172", "933AC7E1-2EB4-4F13-B844-0E14E2AEF915",
                                        "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F"};
    for (size_t i = 0; i < sizeof types / sizeof *types; i++) if (!strcasecmp(type, types[i])) return 1;
    return 0;
}

// The folder in RAM is /mnt10 to the computer, whatever folder it is here:
// Apple's older ramdisks have no /mnt10, so another empty one is taken.
static int ram_path(char *path, size_t max) {
    if (strncmp(path, "/mnt10/", 7) || !strcmp(ram_dir, "/mnt10")) return 0;
    char real[512];
    if (snprintf(real, sizeof real, "%s/%s", ram_dir, path + 7) >= (int)max) return -1;
    strlcpy(path, real, max);
    return 0;
}

static void ram_choose(void) {
    const char *given = getenv("ORCHARD_RAM"), *const candidates[] = {"/mnt10", "/mnt9", "/mnt8", "/mnt5", "/mnt4", "/mnt1", NULL};
    struct stat st;
    for (int i = 0; !given && candidates[i]; i++)
        if (!stat(candidates[i], &st) && S_ISDIR(st.st_mode)) given = candidates[i];
    if (!given || strlen(given) > 40) return;
    snprintf(ram_dir, sizeof ram_dir, "%s", given);
    snprintf(ram_bin, sizeof ram_bin, "%s/bin", given);
    snprintf(ram_toybox, sizeof ram_toybox, "%s/bin/toybox", given);
    snprintf(log_path, sizeof log_path, "%s/orchard.log", given);
}

// ---- log --------------------------------------------------------------

static char logbuf[LOG_MAX];
static size_t loglen;
static struct timespec started;

// What the program's processes share (the log, a split's state) is files in
// the folder in RAM. Where no folder takes files (iOS 12's ramdisk: no
// tmpfs, and a root the kernel keeps read-only), each is a piece of shared
// memory by the file's name instead: its length, then its bytes.
#define KEPT_MAX (128 << 10)
static uint8_t *kept_map(const char *path, int create) {
    const char *file = strrchr(path, '/');
    char name[32];
    snprintf(name, sizeof name, "/o.%s", file ? file + 1 : path);
    int fd = shm_open(name, O_RDWR | (create ? O_CREAT : 0), 0600);
    if (fd < 0) return NULL;
    // Sized once, by whoever made it (a second ftruncate is refused).
    ftruncate(fd, KEPT_MAX);
    uint8_t *m = mmap(NULL, KEPT_MAX, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    return m == MAP_FAILED ? NULL : m;
}

static void kept_write(const char *path, const void *data, size_t n, int append) {
    uint8_t *m = kept_map(path, 1);
    if (!m) return;
    uint32_t had = 0;
    memcpy(&had, m, 4);
    const uint32_t most = KEPT_MAX - 8;
    if (!append || had > most) had = 0;
    if (n > most / 2) n = most / 2;
    if (had + n > most) {  // keep the newest half
        memmove(m + 8, m + 8 + had - most / 2, most / 2);
        had = most / 2;
    }
    memcpy(m + 8 + had, data, n);
    had += (uint32_t)n;
    memcpy(m, &had, 4);
    m[4] = 1;  // there, even when empty
    munmap(m, KEPT_MAX);
}

// The bytes kept (at most `max`, the newest), or -1 when nothing is.
static ssize_t kept_read(const char *path, void *out, size_t max) {
    uint8_t *m = kept_map(path, 0);
    if (!m) return -1;
    uint32_t had = 0;
    memcpy(&had, m, 4);
    ssize_t n = -1;
    if (m[4] && had <= KEPT_MAX - 8) {
        n = had > max ? (ssize_t)max : (ssize_t)had;
        memcpy(out, m + 8 + had - n, (size_t)n);
    }
    munmap(m, KEPT_MAX);
    return n;
}

// 0 when it was there.
static int kept_remove(const char *path) {
    uint8_t *m = kept_map(path, 0);
    if (!m) return -1;
    int was = m[4];
    memset(m, 0, 8);
    munmap(m, KEPT_MAX);
    return was ? 0 : -1;
}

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
    // Every connection is its own process: the shared log is a file in RAM.
#ifndef ORCHARD_SLOT
    if (ram_refused) { kept_write(log_path, line, (size_t)n, 1); return; }
#endif
    int f = open(log_path, O_WRONLY | O_APPEND | O_CREAT, 0644);
    if (f >= 0) { write(f, line, n); close(f); }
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
static long long number(const char *line, const char *key, long long otherwise) {
    const char *p = field(line, key);
    return p && (*p == '-' || (*p >= '0' && *p <= '9')) ? strtoll(p, NULL, 10) : otherwise;
}
static int boolean(const char *line, const char *key) {
    const char *p = field(line, key);
    return p && !strncmp(p, "true", 4);
}
// A JSON array of strings, unescaped into `store`; the count, or -1.
static int strings(const char *line, const char *key, char **out, int max, char *store, size_t room) {
    const char *p = field(line, key);
    if (!p || *p != '[') return -1;
    int n = 0;
    size_t used = 0;
    for (p++;;) {
        while (*p == ' ' || *p == ',') p++;
        if (*p == ']') return n;
        if (*p != '"' || n == max) return -1;
        out[n++] = store + used;
        for (p++; *p && *p != '"'; p++) {
            char c = *p;
            if (c == '\\') {
                p++;
                c = *p == 'n' ? '\n' : *p == 't' ? '\t' : *p;
                if (*p == 'u') { c = (char)strtol((char[5]){p[1], p[2], p[3], p[4], 0}, NULL, 16); p += 4; }
            }
            if (used + 2 > room) return -1;
            store[used++] = c;
        }
        if (*p != '"') return -1;
        store[used++] = 0;
        p++;
    }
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

// The storage is read and written one sector at a time, through a buffer
// that starts on a page. A longer request the kernel's block layer splits,
// and it issues the second piece from where the first one completes: the
// storage driver of the A8 (AppleStorageProcessor, iOS 12.5.8) panics there
// ("ASP - Command issue is illegal in workloop context").
static uint32_t raw_sector = 512;
static uint8_t raw_piece[65536] __attribute__((aligned(16384)));

static int readat(int fd, void *dst, size_t n, uint64_t at) {
    uint8_t *out = dst;
    while (n) {
        uint64_t start = at - at % raw_sector;
        size_t skip = (size_t)(at - start), take = raw_sector - skip;
        if (take > n) take = n;
        ssize_t got = pread(fd, raw_piece, raw_sector, (off_t)start);
        if (got < (ssize_t)(skip + take)) { if (got >= 0) errno = EIO; return -1; }
        memcpy(out, raw_piece + skip, take);
        out += take; at += take; n -= take;
    }
    return 0;
}

// `n` bytes at `at`, both whole sectors.
static int writeat(int fd, const void *src, size_t n, uint64_t at) {
    const uint8_t *in = src;
    if (at % raw_sector || n % raw_sector) { errno = EINVAL; return -1; }
    for (; n; in += raw_sector, at += raw_sector, n -= raw_sector) {
        memcpy(raw_piece, in, raw_sector);
        ssize_t put = pwrite(fd, raw_piece, raw_sector, (off_t)at);
        if (put != (ssize_t)raw_sector) { if (put >= 0) errno = EIO; return -1; }
    }
    return 0;
}

// Runs a program; its output goes into `capture` where given, else into the
// log. The exit status, 128 + a signal, or -1 when it could not start.
static int run_into(const char *const argv[], int seconds, buf *capture) {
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
        if (capture) putf(capture, "%s: cannot start: %s\n", argv[0], strerror(err));
        else say("  %s: cannot start: %s", argv[0], strerror(err));
        return -1;
    }
    fcntl(pipefd[0], F_SETFL, O_NONBLOCK);
    buf out = {0};
    char chunk[4096];
    int status = -1, killed = 0;
    for (int ticks = 0;; ticks++) {
        ssize_t r;
        while ((r = read(pipefd[0], chunk, sizeof chunk)) > 0) if (out.n < (1 << 20)) put(&out, chunk, r);
        pid_t ended = waitpid(pid, &status, WNOHANG);
        if (ended == pid) break;
        // Reaped already (SIGCHLD is ignored where the kernel does it): ended, status unknown.
        if (ended < 0 && errno == ECHILD) { status = 0; break; }
        if (ticks > seconds * 10) {
            // A mount stuck in the kernel does not end when killed (the data
            // volume before the Secure Enclave runs, iOS 12): it is left.
            kill(pid, SIGKILL);
            for (int i = 0; i < 50 && waitpid(pid, &status, WNOHANG) == 0; i++) usleep(100000);
            killed = 1;
            break;
        }
        usleep(100000);
    }
    ssize_t r;
    while ((r = read(pipefd[0], chunk, sizeof chunk)) > 0) if (out.n < (1 << 20)) put(&out, chunk, r);
    close(pipefd[0]);
    status = killed ? -1 : WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    if (capture) {
        if (out.n) put(capture, out.p, out.n);
        if (killed) putf(capture, "%s: killed after %d s\n", argv[0], seconds);
    } else {
        for (char *line = out.n ? strtok(out.p, "\n") : NULL; line; line = strtok(NULL, "\n")) say("  | %s", line);
        if (killed) say("  %s: killed after %d s", argv[0], seconds);
    }
    free(out.p);
    return status;
}

static int run(const char *const argv[], int seconds) { return run_into(argv, seconds, NULL); }

// A program named without a path, looked up where the ramdisk and the
// files the computer puts keep them.
static int resolve(const char *name, char *out, size_t max) {
    if (strchr(name, '/')) { strlcpy(out, name, max); return 0; }
    const char *dirs[] = {ram_bin, ram_dir, "/sbin", "/usr/sbin", "/bin", "/usr/bin", "/usr/libexec", "/usr/local/bin", NULL};
    for (int i = 0; dirs[i]; i++) {
        snprintf(out, max, "%s/%s", dirs[i], name);
        if (!access(out, X_OK)) return 0;
    }
    return -1;
}

// ---- base64 -------------------------------------------------------------

static const char B64[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

static void b64_put(buf *b, const uint8_t *p, size_t n) {
    char q[4];
    for (size_t i = 0; i < n; i += 3) {
        uint32_t v = p[i] << 16 | (i + 1 < n ? p[i + 1] << 8 : 0) | (i + 2 < n ? p[i + 2] : 0);
        q[0] = B64[v >> 18 & 63];
        q[1] = B64[v >> 12 & 63];
        q[2] = i + 1 < n ? B64[v >> 6 & 63] : '=';
        q[3] = i + 2 < n ? B64[v & 63] : '=';
        put(b, q, 4);
    }
}

// Decodes base64 from `in` (up to a quote or the end) into `out`; its length.
static size_t b64_get(const char *in, uint8_t *out) {
    size_t n = 0;
    uint32_t v = 0;
    int bits = 0;
    for (; *in && *in != '"'; in++) {
        const char *c = strchr(B64, *in);
        if (!c || *in == '=') continue;
        v = v << 6 | (uint32_t)(c - B64);
        bits += 6;
        if (bits >= 8) { bits -= 8; out[n++] = (uint8_t)(v >> bits); }
    }
    return n;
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
    // The file system in it, where its first blocks say: "ext4", "FAT", or
    // nothing (never the engine's "Not inspected", which says nothing).
    char contents[8];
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

// The storage inspect() last read, and its newest checkpoint's space
// manager, kept for `spacemap`.
static char storage_path[256];
static uint8_t space_manager[65536], nx_super[65536];
static uint32_t space_block;
static uint64_t container_base;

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
        memcpy(space_manager, sm, block);
        memcpy(nx_super, c, block);
        space_block = block;
        container_base = base;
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
        int writable = -1;
        v = IORegistryEntryCreateCFProperty(m, CFSTR("Writable"), kCFAllocatorDefault, 0);
        if (v && CFGetTypeID(v) == CFBooleanGetTypeID()) writable = CFBooleanGetValue(v);
        if (v) CFRelease(v);
        io_name_t cls = "", parent_cls = "";
        IOObjectGetClass(m, cls);
        io_registry_entry_t parent = 0;
        if (!IORegistryEntryGetParentEntry(m, kIOServicePlane, &parent)) { IOObjectGetClass(parent, parent_cls); IOObjectRelease(parent); }
        say("IOMedia %s: %s, %lld bytes, whole %d, writable %d, content \"%s\", under %s", bsd, cls, size, whole, writable, content, parent_cls);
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
                raw_sector = sector;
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
    strlcpy(storage_path, path, sizeof storage_path);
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
    raw_sector = l->sector;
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
#ifndef ORCHARD_SLOT
        if (strcmp(p->type, APFS_TYPE)) {
            static uint8_t start[4096];
            if (!readat(fd, start, sizeof start, (uint64_t)p->first * l->sector)) {
                // ext2/3/4: the superblock's magic at 1024 + 56. FAT: a boot
                // sector with its signature and the type's name.
                if (start[1080] == 0x53 && start[1081] == 0xef) strlcpy(p->contents, "ext4", sizeof p->contents);
                else if (start[510] == 0x55 && start[511] == 0xaa && (!memcmp(start + 82, "FAT", 3) || !memcmp(start + 54, "FAT", 3))) strlcpy(p->contents, "FAT", sizeof p->contents);
            }
        }
#endif
        if (!strcmp(p->type, APFS_TYPE)) {
            // tvOS 14 and later keep Apple's recovery system in a second, small
            // APFS partition at the end of an Apple TV HD's disk: the system's
            // own is the largest.
            const part *other = l->apfs >= 0 ? &l->parts[l->apfs] : NULL;
            if (!other || p->last - p->first > other->last - other->first) l->apfs = l->count - 1;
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

// Where the container's used blocks are, from its allocation bitmap
// (container metadata, not encrypted): the highest used block and the used
// blocks in each GB of the container. Needs a fresh inspect().
static int spacemap(buf *b) {
    const uint8_t *sm = space_manager;
    uint32_t block = space_block;
    if (!block) { say("spacemap: no space manager read"); return -1; }
    uint64_t blocks_per_chunk = le32(sm + 36), chunk_count = le64(sm + 56), count = le64(sm + 48);
    uint32_t cib_count = le32(sm + 64), cab_count = le32(sm + 68), addr_offset = le32(sm + 80);
    if (cab_count || !cib_count || addr_offset + 8ull * cib_count > block) {
        say("spacemap: %u CABs, %u CIBs: not read here", cab_count, cib_count);
        return -1;
    }
    int fd = open(storage_path, O_RDONLY);
    if (fd < 0) { say("spacemap: %s: %s", storage_path, strerror(errno)); return -1; }
    uint64_t gb = (1ull << 30) / block, bands = count / gb + 1, highest = 0;
    uint64_t *used = calloc(bands, sizeof *used);
    static uint8_t cib[65536], bitmap[65536];
    uint64_t chunks = 0;
    for (uint32_t c = 0; c < cib_count; c++) {
        uint64_t at = le64(sm + addr_offset + 8ull * c);
        if (readat(fd, cib, block, container_base + at * block) || !apfs_valid(cib, block)) { say("spacemap: CIB %u unreadable", c); close(fd); free(used); return -1; }
        uint32_t infos = le32(cib + 36);
        for (uint32_t i = 0; i < infos && 40 + 32ull * (i + 1) <= block; i++, chunks++) {
            const uint8_t *ci = cib + 40 + 32 * i;
            uint64_t start = le64(ci + 8), bitmap_at = le64(ci + 24);
            uint32_t n = le32(ci + 16), free_ = le32(ci + 20);
            if (free_ >= n) continue;
            if (!bitmap_at) { for (uint64_t k = 0; k < n; k++) used[(start + k) / gb]++; if (start + n - 1 > highest) highest = start + n - 1; continue; }
            if (readat(fd, bitmap, block, container_base + bitmap_at * block)) { say("spacemap: bitmap at %llu unreadable", (unsigned long long)bitmap_at); close(fd); free(used); return -1; }
            for (uint64_t k = 0; k < n; k++) {
                if (bitmap[k / 8] >> (k % 8) & 1) {
                    used[(start + k) / gb]++;
                    if (start + k > highest) highest = start + k;
                }
            }
        }
    }
    close(fd);
    // Once in the log: where the used space ends says whether APFS's
    // minimum follows what is used or where it lies.
    static int said;
    if (!said++) say("spacemap: the last used block ends at %llu bytes of the container's %llu", (unsigned long long)((highest + 1) * block), (unsigned long long)(count * block));
    putf(b, "{\"blockSize\":%u,\"blocks\":%llu,\"chunksRead\":%llu,\"chunks\":%llu,\"blocksPerChunk\":%llu,\"highestUsedBlock\":%llu,\"highestUsedBytes\":%llu,\"usedBlocksPerGB\":[",
         block, (unsigned long long)count, (unsigned long long)chunks, (unsigned long long)chunk_count, (unsigned long long)blocks_per_chunk,
         (unsigned long long)highest, (unsigned long long)((highest + 1) * block));
    for (uint64_t i = 0; i < bands; i++) putf(b, "%s%llu", i ? "," : "", (unsigned long long)used[i]);
    puts_(b, "]}");
    free(used);
    return 0;
}

// The system snapshot as the layout reports it (system_snapshot), or empty.
static char snapshot_json[400];

static void layout_json(buf *b, const layout *l, const char *dev) {
    putf(b, "{\"revision\":\"%s\",\"diskID\":\"%s\",\"diskName\":\"%s\",\"deviceName\":", l->revision, l->disk_id, disk);
    putstr(b, dev, strlen(dev));
    putf(b, ",\"sectorSize\":%u,\"totalBlocks\":%llu,\"firstUsableLBA\":%llu,\"lastUsableLBA\":%llu,\"partitions\":[",
         l->sector, (unsigned long long)l->blocks, (unsigned long long)l->first_usable, (unsigned long long)l->last_usable);
    for (int i = 0; i < l->count; i++) {
        const part *p = &l->parts[i];
        int apfs = !strcmp(p->type, APFS_TYPE), linux_ = is_linux(p->type);
        putf(b, "%s{\"id\":\"%s\",\"name\":", i ? "," : "", p->id);
        putstr(b, p->name, strlen(p->name));
        putf(b, ",\"bsdName\":\"%ss%d\",\"kind\":\"%s\",\"firstLBA\":%lld,\"lastLBA\":%lld,\"typeGUID\":\"%s\",\"contents\":\"%s\"}",
             disk, p->index, apfs ? "apfs" : linux_ ? "linux" : "other", (long long)p->first, (long long)p->last, p->type,
             apfs ? "APFS" : p->contents);
    }
    putf(b, "],\"containerID\":\"%s\",\"backingPartitionID\":\"%s\",\"containerBytes\":%lld,\"allocatedBytes\":%lld,"
            "\"minimumContainerBytes\":",
         l->container_id, l->parts[l->apfs].id, (long long)l->capacity, (long long)l->allocated);
    if (l->minimum > 0) putf(b, "%lld", (long long)l->minimum);
    else puts_(b, "null");
    puts_(b, ",\"growthSupported\":true,\"issue\":null");
    if (snapshot_json[0]) {
        puts_(b, ",\"systemSnapshot\":");
        puts_(b, snapshot_json);
    }
    puts_(b, "}");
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
    char own[512];
    struct stat own_st;
    // Before iOS 13: on the system volume itself.
    snprintf(own, sizeof own, "%s/usr/standalone/firmware/sep-firmware.img4", v->mnt);
    if (!stat(own, &own_st)) {
        say("Secure Enclave firmware: %s (%lld bytes)", own, (long long)own_st.st_size);
        if (!sep_firmware[0]) strlcpy(sep_firmware, own, sizeof sep_firmware);
    }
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
    // The kernel publishes the container as a disk of its own (disk1 on
    // the J71b), its volumes as that disk's slices.
    char container[32];
    snprintf(container, sizeof container, "%ss%d", disk, part_index);
    io_iterator_t it = 0;
    if (!IOServiceGetMatchingServices(MACH_PORT_NULL, IOServiceMatching("AppleAPFSContainerScheme"), &it)) {
        io_object_t scheme;
        while ((scheme = IOIteratorNext(it))) {
            CFTypeRef v = IORegistryEntrySearchCFProperty(scheme, kIOServicePlane, CFSTR("BSD Name"), kCFAllocatorDefault,
                                                          kIORegistryIterateRecursively | kIORegistryIterateParents);
            char physical[32] = "";
            if (v && CFGetTypeID(v) == CFStringGetTypeID()) CFStringGetCString(v, physical, sizeof physical, kCFStringEncodingUTF8);
            if (v) CFRelease(v);
            io_iterator_t kids = 0;
            if (!strcmp(physical, container) && !IORegistryEntryGetChildIterator(scheme, kIOServicePlane, &kids)) {
                io_object_t media;
                while ((media = IOIteratorNext(kids))) {
                    CFTypeRef n = IORegistryEntryCreateCFProperty(media, CFSTR("BSD Name"), kCFAllocatorDefault, 0);
                    if (n && CFGetTypeID(n) == CFStringGetTypeID()) CFStringGetCString(n, container, sizeof container, kCFStringEncodingUTF8);
                    if (n) CFRelease(n);
                    IOObjectRelease(media);
                }
                IOObjectRelease(kids);
            }
            IOObjectRelease(scheme);
        }
        IOObjectRelease(it);
    }
    say("the APFS container's volumes: /dev/%ssN", container);
    for (int s = 1; s <= 11 && nvolumes < 11; s++) {
        volume *v = &volumes[nvolumes];
        snprintf(v->dev, sizeof v->dev, "/dev/%ss%d", container, s);
        struct stat st;
        if (stat(v->dev, &st)) continue;
        snprintf(v->mnt, sizeof v->mnt, "%s/mnt%d", base, nvolumes + 1);
        nvolumes++;
        if (mount_ro(v)) find_sep(v);
    }
    // Started through Pongo, the Secure Enclave runs already: Pongo brought
    // it up before the kernel, and says so in the boot arguments.
    char bootargs[1024] = "";
    size_t bootargs_size = sizeof bootargs - 1;
    sysctlbyname("kern.bootargs", bootargs, &bootargs_size, NULL, 0);
    if (strstr(bootargs, "orchard-sep=up")) {
        snprintf(sep_result, sizeof sep_result, "the Secure Enclave was started before the kernel (Pongo); nothing loaded");
        say("%s", sep_result);
    } else if (!sep_firmware[0]) {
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

// ---- the split ------------------------------------------------------------
//
// `split` as the companion's engine answers it (companion/PROTOCOL.md): the
// volumes the shrink needs are brought up, Apple's APFSContainerResize
// shrinks the container in one call, and the GPT is written to match. A
// process of its own does it, so the connection keeps answering; what it
// reports is kept in the RAM folder, for every connection to read.

static void put64(uint8_t *p, uint64_t v) { for (int i = 0; i < 8; i++) p[i] = (uint8_t)(v >> (8 * i)); }
static void put32(uint8_t *p, uint32_t v) { for (int i = 0; i < 4; i++) p[i] = (uint8_t)(v >> (8 * i)); }

static void operation_path(char *out, size_t max, const char *ext) {
#ifdef ORCHARD_TEST
    snprintf(out, max, "%s.operation.%s", DISK, ext);
#else
    snprintf(out, max, "%s/operation.%s", ram_dir, ext);
#endif
}

// When the split's one step (Apple's resize call) started, in seconds since
// 2001: stepStartedAt, from which the installer tells a stuck shrink from a
// slow one (orchard_flow::SplitProgress::stuck_after). 0 until it starts.
static double step_began;

static double since_2001(void) { return (double)time(NULL) - 978307200.0; }

// The engine's `Operation`, the parts the installer reads (dates as seconds
// since 2001). The whole shrink is one step, from BEFORE to TARGET.
static void operation_write(const char *status, const char *message, long long target, long long before, long long observed) {
    static double began;
    double now = since_2001();
    if (!began) began = now;
    buf b = {0};
    putf(&b, "{\"id\":\"ramdisk\",\"status\":\"%s\",\"message\":", status);
    if (message) putstr(&b, message, strlen(message));
    else puts_(&b, "null");
    putf(&b, ",\"plan\":{\"targetBytes\":%lld,\"before\":{\"containerBytes\":%lld}},\"observedCapacityBytes\":%lld,"
             "\"startedAt\":%.1f,\"lastConfirmedAt\":%.1f,\"apfsStep\":{\"fromBytes\":%lld,\"targetBytes\":%lld}",
         target, before, observed, began, now, before, target);
    if (step_began) putf(&b, ",\"stepStartedAt\":%.1f", step_began);
    puts_(&b, "}");
    char path[96], tmp[96];
    operation_path(path, sizeof path, "json");
    operation_path(tmp, sizeof tmp, "tmp");
    int fd = ram_refused ? -1 : open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (ram_refused) kept_write(path, b.p, b.n, 0);
    if (fd >= 0) {
        write(fd, b.p, b.n);
        close(fd);
        rename(tmp, path);
    }
    free(b.p);
    say("split: %s%s%s", status, message ? ": " : "", message ? message : "");
}

// One of the operation's files (or what is kept in its place), as text:
// its length, or -1 when it is not there.
static ssize_t operation_read(const char *ext, char *text, size_t max) {
    char path[96];
    operation_path(path, sizeof path, ext);
    ssize_t n;
    if (ram_refused) n = kept_read(path, text, max - 1);
    else {
        int fd = open(path, O_RDONLY);
        n = fd >= 0 ? read(fd, text, max - 1) : -1;
        if (fd >= 0) close(fd);
    }
    text[n > 0 ? n : 0] = 0;
    return n;
}

// Puts one of the operation's files there with `text`, or takes it away
// (0 when it was there).
static void operation_put(const char *ext, const char *text) {
    char path[96];
    operation_path(path, sizeof path, ext);
    if (ram_refused) { kept_write(path, text, strlen(text), 0); return; }
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd >= 0) { write(fd, text, strlen(text)); close(fd); }
}

static int operation_remove(const char *ext) {
    char path[96];
    operation_path(path, sizeof path, ext);
    return ram_refused ? kept_remove(path) : unlink(path);
}

// The operation as last written, or null; one a process that is gone left
// running reads as stopped.
static void operation_json(buf *b) {
    char text[2048] = "";
    ssize_t n = operation_read("json", text, sizeof text);
    if (n <= 0) { puts_(b, "null"); return; }
    char *running = strstr(text, "\"status\":\"running\"");
    if (running) {
        char digits[24] = "";
        operation_read("pid", digits, sizeof digits);
        pid_t pid = (pid_t)atoi(digits);
        if (pid <= 0 || (kill(pid, 0) && errno == ESRCH)) memcpy(running, "\"status\":\"stopped\"", 18);
    }
    puts_(b, text);
}

#ifndef ORCHARD_SLOT
// The container's volumes as the disk itself has them: each one's place in
// the container's list, its role and its name, from its superblock. Found
// through the container's object map, as of the checkpoint inspect() took.
// No part of it is encrypted, and none depends on what a kernel publishes.
// `used`, `reserved` and `quota` in bytes (0: none), as the volume's
// superblock has them; a snapshot's blocks count as the volume's.
typedef struct { int index; unsigned role; char name[64]; uint64_t used, reserved, quota, snapshots, files; } disk_volume;

static const char *role_name(unsigned role) {
    switch (role) {
        case 0x0001: return "System";
        case 0x0002: return "User";
        case 0x0010: return "Preboot";
        case 0x0040: return "Data";
        case 0x0080: return "Baseband";
        case 0x00c0: return "Update";
        case 0x0100: return "xART";
        case 0x0140: return "Hardware";
        default: return "";
    }
}

// The newest address the object map has for `oid`, walking its B-tree from
// `node` (a physical block); 0 when it has none.
static uint64_t omap_find(int fd, uint64_t node, uint64_t oid, int depth, uint64_t *newest) {
    uint32_t block = space_block;
    uint8_t *n = malloc(block);
    uint64_t found = 0;
    if (!n || depth > 6 || readat(fd, n, block, container_base + node * block) || !apfs_valid(n, block)) { free(n); return 0; }
    unsigned flags = n[32] | n[33] << 8, level = n[34] | n[35] << 8, toc_off = n[40] | n[41] << 8, toc_len = n[42] | n[43] << 8;
    uint32_t keys = le32(n + 36);
    size_t key_area = 56 + toc_off + toc_len, value_end = block - ((flags & 1) ? 40 : 0);
    for (uint32_t i = 0; i < keys && (flags & 4); i++) {
        const uint8_t *entry = n + 56 + toc_off + (size_t)i * 4;
        size_t k = entry[0] | entry[1] << 8, v = entry[2] | entry[3] << 8;
        if (56 + toc_off + (size_t)i * 4 + 4 > key_area || key_area + k + 16 > block || v > value_end || v < (level ? 8u : 16u)) break;
        uint64_t key_oid = le64(n + key_area + k), key_xid = le64(n + key_area + k + 8);
        const uint8_t *value = n + value_end - v;
        if (level) {
            // A child holds the keys from its own first one up to the next child's.
            uint64_t next_oid = ~0ull;
            if (i + 1 < keys) {
                const uint8_t *e2 = n + 56 + toc_off + (size_t)(i + 1) * 4;
                next_oid = le64(n + key_area + (e2[0] | e2[1] << 8));
            }
            if (key_oid <= oid && oid <= next_oid) {
                uint64_t below = omap_find(fd, le64(value), oid, depth + 1, newest);
                if (below) found = below;
            }
        } else if (key_oid == oid && key_xid >= *newest) {
            *newest = key_xid;
            found = le64(value + 8);
        }
    }
    free(n);
    return found;
}

static int disk_volumes(disk_volume *out, int max) {
    int fd = open(storage_path, O_RDONLY), n = 0;
    uint32_t block = space_block;
    if (fd < 0 || !block) { if (fd >= 0) close(fd); return 0; }
    static uint8_t o[65536], v[65536];
    uint64_t omap = le64(nx_super + 160);
    uint32_t most = le32(nx_super + 180);
    if (!readat(fd, o, block, container_base + omap * block) && apfs_valid(o, block)) {
        uint64_t tree = le64(o + 48);
        for (uint32_t i = 0; i < most && i < 100 && n < max; i++) {
            uint64_t oid = le64(nx_super + 184 + 8 * (size_t)i), newest = 0;
            if (!oid) continue;
            uint64_t at = omap_find(fd, tree, oid, 0, &newest);
            if (!at || readat(fd, v, block, container_base + at * block) || !apfs_valid(v, block) || memcmp(v + 32, "APSB", 4)) {
                say("volume %u of the container (object %llu): its superblock was not found", i, (unsigned long long)oid);
                continue;
            }
            disk_volume *d = &out[n++];
            d->index = (int)le32(v + 36);
            d->role = v[964] | v[965] << 8;
            memcpy(d->name, v + 704, sizeof d->name - 1);
            d->name[sizeof d->name - 1] = 0;
            d->reserved = le64(v + 72) * block;
            d->quota = le64(v + 80) * block;
            d->used = le64(v + 88) * block;
            d->files = le64(v + 184);
            d->snapshots = le64(v + 216);
        }
    }
    close(fd);
    // Once per connection: what fills the container, volume by volume.
    static int told;
    if (!told && n) {
        told = 1;
        uint64_t sum = 0;
        for (int i = 0; i < n; i++) {
            sum += out[i].used;
            say("volume %d \"%s\" (%s): %llu bytes used, %llu snapshots, %llu files, reserve %llu, quota %llu", out[i].index, out[i].name, role_name(out[i].role),
                (unsigned long long)out[i].used, (unsigned long long)out[i].snapshots, (unsigned long long)out[i].files, (unsigned long long)out[i].reserved, (unsigned long long)out[i].quota);
        }
        say("the volumes use %llu bytes together", (unsigned long long)sum);
    }
    return n;
}
#endif

#ifndef ORCHARD_SLOT
// The iOS installed under `root`, as its SystemVersion.plist says (either
// property list format). 0 with the build; the version where it is told.
static int system_version(const char *root, char *build, size_t bmax, char *version, size_t vmax) {
    char path[600];
    static uint8_t bytes[65536];
    snprintf(path, sizeof path, "%s/System/Library/CoreServices/SystemVersion.plist", root);
    int f = open(path, O_RDONLY);
    if (f < 0) return -1;
    ssize_t n = read(f, bytes, sizeof bytes);
    close(f);
    if (n <= 0) return -1;
    build[0] = version[0] = 0;
    CFDataRef data = CFDataCreate(kCFAllocatorDefault, bytes, (CFIndex)n);
    CFPropertyListRef list = data ? CFPropertyListCreateWithData(kCFAllocatorDefault, data, kCFPropertyListImmutable, NULL, NULL) : NULL;
    if (list && CFGetTypeID(list) == CFDictionaryGetTypeID()) {
        CFTypeRef b = CFDictionaryGetValue(list, CFSTR("ProductBuildVersion")), v = CFDictionaryGetValue(list, CFSTR("ProductVersion"));
        if (b && CFGetTypeID(b) == CFStringGetTypeID()) CFStringGetCString(b, build, (CFIndex)bmax, kCFStringEncodingUTF8);
        if (v && CFGetTypeID(v) == CFStringGetTypeID()) CFStringGetCString(v, version, (CFIndex)vmax, kCFStringEncodingUTF8);
    }
    if (list) CFRelease(list);
    if (data) CFRelease(data);
    return build[0] ? 0 : -1;
}

// The names of the snapshots of the volume mounted at `path`, one a line.
// 0, or the system's error number.
static int snapshots_of(const char *path, char *names, size_t max) {
    int fdir = open(path, O_RDONLY | O_DIRECTORY), count, err = 0;
    size_t n = 0;
    names[0] = 0;
    if (fdir < 0) return errno;
    struct attrlist al = {0};
    al.bitmapcount = ATTR_BIT_MAP_COUNT;
    al.commonattr = ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME;
    static char raw[16384];
    while ((count = fs_snapshot_list(fdir, &al, raw, sizeof raw, 0)) > 0) {
        const char *p = raw;
        for (int i = 0; i < count; i++) {
            uint32_t len;
            memcpy(&len, p, 4);
            const char *ref = p + 4 + sizeof(attribute_set_t);
            attrreference_t ar;
            memcpy(&ar, ref, sizeof ar);
            const char *nm = ref + ar.attr_dataoffset;
            if (n + 300 < max) n += (size_t)snprintf(names + n, max - n, "%s\n", nm);
            p += len;
        }
    }
    if (count < 0) err = errno;
    close(fdir);
    return err;
}
#endif

#if !defined(ORCHARD_TEST) && !defined(ORCHARD_SLOT)
// The container's volumes as the kernel publishes them, each with what the
// disk says of it. A volume is the container's when one of the disks above
// it in the registry is iOS's partition. The disk's word on its role counts;
// the registry's own (where this kernel gives one) only without it.
typedef struct { char dev[32], role[32], name[64], registry[96]; int ours, index; } apfs_volume;

static void cf_text(io_object_t o, CFStringRef key, char *out, size_t max) {
    CFTypeRef v = IORegistryEntryCreateCFProperty(o, key, kCFAllocatorDefault, 0);
    if (v && CFGetTypeID(v) == CFArrayGetTypeID() && CFArrayGetCount(v) > 0) {
        CFTypeRef first = CFArrayGetValueAtIndex(v, 0);
        if (CFGetTypeID(first) == CFStringGetTypeID()) CFStringGetCString(first, out, (CFIndex)max, kCFStringEncodingUTF8);
    } else if (v && CFGetTypeID(v) == CFStringGetTypeID()) CFStringGetCString(v, out, (CFIndex)max, kCFStringEncodingUTF8);
    if (v) CFRelease(v);
}

// Every APFS volume the kernel has, the container's marked; `all` also
// keeps the others (the ramdisk's own), for the `volumes` request.
static int list_volumes(int part_index, apfs_volume *out, int max, int all) {
    char partition[32];
    snprintf(partition, sizeof partition, "%ss%d", disk, part_index);
    static disk_volume on_disk[32];
    int nd = disk_volumes(on_disk, 32), n = 0;
    io_iterator_t it = 0;
    if (IOServiceGetMatchingServices(MACH_PORT_NULL, IOServiceMatching("IOMedia"), &it)) { say("volumes: the registry lists no disks"); return 0; }
    io_object_t m;
    while ((m = IOIteratorNext(it))) {
        io_name_t cls = "";
        IOObjectGetClass(m, cls);
        if (strcmp(cls, "AppleAPFSVolume") || n >= max) { IOObjectRelease(m); continue; }
        apfs_volume v;
        memset(&v, 0, sizeof v);
        v.index = -1;
        char bsd[24] = "", role[32] = "", full[64] = "", chain[96] = "";
        cf_text(m, CFSTR("BSD Name"), bsd, sizeof bsd);
        cf_text(m, CFSTR("Role"), role, sizeof role);
        cf_text(m, CFSTR("FullName"), full, sizeof full);
        // Up the registry: the disks this volume lies on.
        io_registry_entry_t at = m;
        IOObjectRetain(at);
        for (int up = 0; up < 12; up++) {
            io_registry_entry_t parent = 0;
            if (IORegistryEntryGetParentEntry(at, kIOServicePlane, &parent)) break;
            IOObjectRelease(at);
            at = parent;
            char above[24] = "";
            cf_text(at, CFSTR("BSD Name"), above, sizeof above);
            if (above[0]) {
                strlcat(chain, chain[0] ? " < " : "", sizeof chain);
                strlcat(chain, above, sizeof chain);
                if (!strcmp(above, partition)) v.ours = 1;
            }
        }
        IOObjectRelease(at);
        IOObjectRelease(m);
        snprintf(v.dev, sizeof v.dev, "/dev/%s", bsd);
        snprintf(v.registry, sizeof v.registry, "role \"%s\", name \"%s\", on %s", role, full, chain[0] ? chain : "nothing named");
        // <container>s<N> is the container's volume N - 1.
        const char *slice = strrchr(bsd, 's');
        int number = slice ? atoi(slice + 1) : 0;
        for (int i = 0; i < nd && v.ours; i++) {
            if (on_disk[i].index != number - 1) continue;
            v.index = on_disk[i].index;
            strlcpy(v.role, role_name(on_disk[i].role), sizeof v.role);
            strlcpy(v.name, on_disk[i].name, sizeof v.name);
        }
        if (v.index < 0) {
            strlcpy(v.role, role, sizeof v.role);
            strlcpy(v.name, full, sizeof v.name);
        }
        say("volume %s: %s; registry: %s; the disk: %s%s%s", v.dev, v.ours ? "the container's" : "another container's", v.registry,
            v.index >= 0 ? "role \"" : "not found", v.index >= 0 ? v.role : "", v.index >= 0 ? "\"" : "");
        if (v.ours || all) out[n++] = v;
    }
    IOObjectRelease(it);
    say("volumes: %d listed, %d on the disk", n, nd);
    return n;
}

static const apfs_volume *volume_of(const apfs_volume *v, int n, const char *what) {
    for (int i = 0; i < n; i++) if (v[i].ours && !strcasecmp(v[i].role, what)) return &v[i];
    for (int i = 0; i < n; i++) if (v[i].ours && !strcasecmp(v[i].name, what)) return &v[i];
    return NULL;
}

// What the kernel itself said last about APFS, into the log: its reason for
// a refusal is there and nowhere else.
int proc_kmsgbuf(void *buffer, uint32_t size);
static void kernel_said(const char *after) {
    static char buf[1 << 20];
    int got = proc_kmsgbuf(buf, sizeof buf - 1);
    if (got <= 0) { say("the kernel's log after %s: not readable (%d, %s)", after, got, strerror(errno)); return; }
    buf[got] = 0;
    char *lines[40];
    int count = 0;
    for (char *line = buf, *end; line && *line; line = end ? end + 1 : NULL) {
        end = strchr(line, '\n');
        if (end) *end = 0;
        if (!*line) continue;
        if (count == 40) memmove(lines, lines + 1, 39 * sizeof *lines), count = 39;
        lines[count++] = line;
    }
    say("the kernel's log after %s: its last %d lines", after, count);
    for (int i = 0; i < count; i++) say("  k| %.900s", lines[i]);
}

static int mount_at(const char *dev, const char *at, int read_only) {
    const char *ro[] = {"/sbin/mount_apfs", "-o", "ro", dev, at, NULL};
    const char *rw[] = {"/sbin/mount_apfs", dev, at, NULL};
    int status = run(read_only ? ro : rw, 90);
    say("mount %s on %s%s: %s", dev, at, read_only ? " read-only" : "", status ? "failed" : "mounted");
    if (status) kernel_said("the refused mount");
    return status;
}

static int mounted_read_only;

// What Apple's restore does before it resizes: the Secure Enclave's storage
// (xART) in place, the Secure Enclave running, and the encrypted volumes
// mounted, which loads their keys. 0, or why not in `why`.
static int ready(int part_index, char *why, size_t max) {
    static apfs_volume v[24];
    int n = list_volumes(part_index, v, 24, 0);
    const apfs_volume *xart = volume_of(v, n, "xART"), *data = volume_of(v, n, "Data"), *user = volume_of(v, n, "User"),
                      *preboot = volume_of(v, n, "Preboot");
    // Before iOS 13 the data volume has the user role, and no volume has the data role.
    if (!data) data = user, user = NULL;
    if (!data) { snprintf(why, max, "No data volume was found among the container's %d volumes (the log lists them).", n); return -1; }
    char bootargs[1024] = "", at[64];
    size_t size = sizeof bootargs - 1;
    sysctlbyname("kern.bootargs", bootargs, &size, NULL, 0);
    int up = strstr(bootargs, "orchard-sep=up") != NULL;
    say("the kernel's arguments: %s", bootargs);
    // Whether the storage can be opened for writing at all (nothing is written).
    const char *const kinds[] = {"/dev/r%s", "/dev/r%ss%d", "/dev/%ss%d"};
    for (int i = 0; i < 3; i++) {
        char path[48];
        snprintf(path, sizeof path, kinds[i], disk, part_index);
        int fd = open(path, O_RDWR);
        say("open %s for writing: %s", path, fd >= 0 ? "ok" : strerror(errno));
        if (fd >= 0) close(fd);
    }
    if (xart) {
        snprintf(at, sizeof at, "%s/mnt7", base);
        if (mount_at(xart->dev, at, 0)) { snprintf(why, max, "The Secure Enclave's storage volume did not mount."); return -1; }
        const char *init[] = {"/usr/libexec/seputil", "--gigalocker-init", NULL};
        int status = run(init, 60);
        say("seputil --gigalocker-init: %d", status);
        // An older iOS's seputil has no such step (none on iOS 12): the data
        // volume's mount below says whether the Secure Enclave has what it needs.
        if (status) say("the Secure Enclave's storage was not started by seputil; going on");
    }
    // Without an xART volume nothing here is mounted for writing, and APFS
    // then refuses the resize as long as a volume is mounted at all: the
    // read-only mount has the container open read-only (status 49182, j81 on
    // iOS 15.8.4, 2026-12-20; a writable mount of the Update or the Preboot
    // volume is refused there, "Permission denied", through the patched
    // kernel too). So the mounts below only load the keys, as Apple's own
    // update does, and are taken off again before the resize.
    mounted_read_only = !xart;
    if (up) say("the Secure Enclave was started before the kernel; nothing loaded");
    else {
        snprintf(at, sizeof at, "%s/mnt6", base);
        if (preboot && !mount_at(preboot->dev, at, 1)) {
            volume p = {"", "", 1};
            strlcpy(p.mnt, at, sizeof p.mnt);
            find_sep(&p);
        }
        // Before iOS 13 there is no Preboot volume: the firmware is on the
        // system volume itself.
        for (int i = 0; i < n && !sep_firmware[0]; i++) {
            if (!v[i].ours || &v[i] == data || &v[i] == xart || &v[i] == preboot || &v[i] == user) continue;
            snprintf(at, sizeof at, "%s/mnt1", base);
            if (mount_at(v[i].dev, at, 1)) continue;
            char path[160];
            struct stat st;
            snprintf(path, sizeof path, "%s/usr/standalone/firmware/sep-firmware.img4", at);
            if (!stat(path, &st)) {
                say("Secure Enclave firmware: %s (%lld bytes)", path, (long long)st.st_size);
                strlcpy(sep_firmware, path, sizeof sep_firmware);
            } else if (unmount(at, 0)) say("unmount %s: %s", at, strerror(errno));
        }
        // Whether the Secure Enclave has what the data volume needs shows
        // when that volume is mounted, below: a failure here is only said.
        if (!sep_firmware[0]) say("no Secure Enclave firmware was found on the device's volumes; going on");
        else {
            const char *load[] = {"/usr/libexec/seputil", "--load", sep_firmware, NULL};
            int status = run(load, 60);
            say("seputil --load: %d", status);
            if (status) say("the Secure Enclave did not take its firmware; going on");
        }
    }
    snprintf(at, sizeof at, "%s/mnt2", base);
    if (mount_at(data->dev, at, 1)) { snprintf(why, max, "The Secure Enclave did not unlock the data volume, so it cannot be resized from here."); return -1; }
    snprintf(at, sizeof at, "%s/mnt3", base);
    if (user && mount_at(user->dev, at, 1)) say("the user volume did not mount; going on");
    return 0;
}

// Which iOS is installed: the system volume says, mounted read-only for the
// moment it is read. No key is needed for it, so neither the Secure Enclave
// nor the data volume is touched: a ramdisk of another iOS version can ask.
static int installed_ios(int part_index, char *build, size_t bmax, char *version, size_t vmax) {
    static apfs_volume v[24];
    int n = list_volumes(part_index, v, 24, 0);
    const apfs_volume *system = volume_of(v, n, "System"), *preboot = volume_of(v, n, "Preboot");
    char at[64];
    snprintf(at, sizeof at, "%s/mnt1", base);
    // Mounted there already (a split before this): read as it is.
    if (!system_version(at, build, bmax, version, vmax)) return 0;
    // The system volume first, then any other that needs no key.
    for (int pass = 0; pass < 2; pass++) {
        for (int i = 0; i < n; i++) {
            if (!v[i].ours || (pass == 0) != (&v[i] == system)) continue;
            if (!strcasecmp(v[i].role, "Data") || !strcasecmp(v[i].role, "User") || !strcasecmp(v[i].role, "xART") || &v[i] == preboot) continue;
            if (mount_at(v[i].dev, at, 1)) continue;
            int found = !system_version(at, build, bmax, version, vmax);
            if (unmount(at, 0)) say("unmount %s: %s", at, strerror(errno));
            if (found) { say("installed: iOS %s (%s), as %s says", version, build, v[i].dev); return 0; }
        }
    }
    // Preboot keeps a copy under the boot's own folder.
    snprintf(at, sizeof at, "%s/mnt6", base);
    int mounted = preboot && !mount_at(preboot->dev, at, 1), found = 0;
    DIR *d = preboot ? opendir(at) : NULL;
    struct dirent *e;
    while (d && !found && (e = readdir(d))) {
        char root[512];
        if (e->d_name[0] == '.') continue;
        snprintf(root, sizeof root, "%s/%s", at, e->d_name);
        found = !system_version(root, build, bmax, version, vmax);
    }
    if (d) closedir(d);
    if (mounted && unmount(at, 0)) say("unmount %s: %s", at, strerror(errno));
    if (found) say("installed: iOS %s (%s), as Preboot says", version, build);
    else say("installed: no volume told which iOS it holds");
    return found ? 0 : -1;
}

// ---- the system snapshot --------------------------------------------------
//
// A restore of iOS 12 to 14 leaves a snapshot of the system volume
// (com.apple.os.update-<hash>; checkra1n renames it orig-fs). Its blocks
// stay where the restore wrote them, the volumes' first metadata at the
// container's end among them, and APFS shrinks past no block a snapshot
// owns: its minimum is then nearly the whole container (126.3 of 128 GB on
// an iPhone 6 Plus with 7 GB used, iOS 12.5.8, 2026-12-21, tools#399).
// Under a running iOS the kernel refuses to remove the snapshot iOS runs
// from; here the system volume is only a disk. iOS then starts from the
// volume itself, as it does once checkra1n renamed the snapshot. From iOS
// 15 on the system volume is sealed and iOS starts from its snapshot
// alone: there it is never offered.

static struct {
    int asked, present, index;
    uint64_t count;
    char dev[32], name[256];
} held;

// How many snapshots the container's volume `index` has, as the disk says
// now; -1 where it can't be read.
static long long snapshots_on_disk(int index) {
    static layout l;
    static disk_volume d[32];
    if (inspect(&l, 0)) return -1;
    int nd = disk_volumes(d, 32);
    for (int i = 0; i < nd; i++) if (d[i].index == index) return (long long)d[i].snapshots;
    return -1;
}

// Finds the system volume's snapshot, once a connection (again after a
// removal), and writes what the layout reports of it. The system volume is
// mounted read-only for the moment it is read; no key is needed for it.
static void system_snapshot(int part_index) {
    if (held.asked) return;
    memset(&held, 0, sizeof held);
    held.asked = 1;
    snapshot_json[0] = 0;
    static apfs_volume v[24];
    static disk_volume d[32];
    int n = list_volumes(part_index, v, 24, 0), nd = disk_volumes(d, 32);
    const apfs_volume *xart = volume_of(v, n, "xART"), *data = volume_of(v, n, "Data"), *user = volume_of(v, n, "User"),
                      *preboot = volume_of(v, n, "Preboot");
    char at[64], build[32] = "", version[32] = "";
    snprintf(at, sizeof at, "%s/mnt1", base);
    // What a stopped split left mounted there.
    unmount(at, 0);
    for (int i = 0; i < n; i++) {
        // Never a volume that needs a key: its mount waits for the Secure Enclave.
        if (!v[i].ours || v[i].index < 0 || &v[i] == data || &v[i] == user || &v[i] == xart || &v[i] == preboot) continue;
        if (v[i].role[0] && strcasecmp(v[i].role, "System")) continue;
        uint64_t count = 0;
        for (int j = 0; j < nd; j++) if (d[j].index == v[i].index) count = d[j].snapshots;
        if (!count || mount_at(v[i].dev, at, 1)) continue;
        static char names[4096];
        int is_system = !system_version(at, build, sizeof build, version, sizeof version);
        int err = is_system ? snapshots_of(at, names, sizeof names) : 0;
        if (unmount(at, 0)) say("unmount %s: %s", at, strerror(errno));
        if (!is_system) continue;
        if (err) { say("the system volume %s has %llu snapshots; their names: %s", v[i].dev, (unsigned long long)count, strerror(err)); return; }
        int major = atoi(version);
        if (major < 12 || major > 14) {
            say("the system volume %s has %llu snapshots; iOS %s starts from its snapshot, so nothing is offered", v[i].dev, (unsigned long long)count, version);
            return;
        }
        for (char *name = strtok(names, "\n"); name; name = strtok(NULL, "\n")) {
            say("the system volume %s (iOS %s) has the snapshot %s", v[i].dev, version, name);
            if (!held.present && (!strncmp(name, "com.apple.os.update-", 20) || !strcmp(name, "orig-fs"))) {
                held.present = 1;
                held.index = v[i].index;
                held.count = count;
                strlcpy(held.dev, v[i].dev, sizeof held.dev);
                strlcpy(held.name, name, sizeof held.name);
            }
        }
        if (held.present) {
            buf j = {0};
            puts_(&j, "{\"name\":");
            putstr(&j, held.name, strlen(held.name));
            puts_(&j, ",\"present\":true,\"removable\":true,\"mountedAsSystem\":false}");
            if (j.n < sizeof snapshot_json) {
                memcpy(snapshot_json, j.p, j.n);
                snapshot_json[j.n] = 0;
            }
            free(j.p);
        }
        return;
    }
}

// Removes the system snapshot `name`: the system volume mounted for
// writing, the snapshot deleted, and the volume kept mounted until the disk
// no longer counts it. The delete only sets the snapshot aside; APFS lets
// its blocks go in the background, and only while the volume is mounted
// (about 30 s on the iPhone 6 Plus; unmounted at once, the next shrink was
// refused as before). 0, or why not in `why`. It can't be undone.
static int remove_system_snapshot(const char *name, char *why, size_t max) {
    if (!held.present || strcmp(name, held.name)) { snprintf(why, max, "Storage changed."); return -1; }
    char at[64];
    snprintf(at, sizeof at, "%s/mnt1", base);
    unmount(at, 0);
    if (mount_at(held.dev, at, 0)) { snprintf(why, max, "The system volume did not mount for writing, so its snapshot stays."); return -1; }
    int fdir = open(at, O_RDONLY | O_DIRECTORY);
    int status = fdir < 0 ? errno : fs_snapshot_delete(fdir, name, 0) ? errno : 0;
    if (fdir >= 0) close(fdir);
    say("fs_snapshot_delete(%s, %s): %d (%s)", at, name, status, status ? strerror(status) : "ok");
    if (status) {
        if (unmount(at, 0)) say("unmount %s: %s", at, strerror(errno));
        snprintf(why, max, "iOS's APFS did not remove the system snapshot (system error %d: %s).", status, strerror(status));
        return -1;
    }
    long long left = -1;
    int waited = 0;
    for (; waited < 90; waited += 2) {
        sleep(2);
        sync();
        left = snapshots_on_disk(held.index);
        if (left >= 0 && (uint64_t)left < held.count) break;
    }
    if (left >= 0 && (uint64_t)left < held.count) say("the disk counts %lld snapshots of the system volume after %d s (%llu before)", left, waited + 2, (unsigned long long)held.count);
    else say("the disk still counts %lld snapshots of the system volume after %d s; going on", left, waited);
    if (unmount(at, 0)) say("unmount %s: %s", at, strerror(errno));
    sync();
    held.asked = 0;
    return 0;
}

#endif
#ifndef ORCHARD_SLOT
#ifndef ORCHARD_TEST
// The kernel refuses to open the whole disk for writing while a volume on
// it is mounted ("Resource busy", J71b 2026-12-16): what ready() mounted is
// unmounted again before the partition table is written. The Secure
// Enclave keeps its storage volume open until it is told to let go.
static void release_volumes(void) {
    char at[64];
    for (int i = 1; i <= 3; i++) {
        snprintf(at, sizeof at, "%s/mnt%d", base, i);
        if (unmount(at, 0) && errno != EINVAL && errno != ENOENT) say("unmount %s: %s", at, strerror(errno));
    }
    const char *shutdown[] = {"/usr/libexec/seputil", "--gigalocker-shutdown", NULL};
    say("seputil --gigalocker-shutdown: %d", run(shutdown, 60));
    for (int i = 6; i <= 7; i++) {
        snprintf(at, sizeof at, "%s/mnt%d", base, i);
        if (unmount(at, 0) && errno != EINVAL && errno != ENOENT) {
            say("unmount %s: %s; forcing", at, strerror(errno));
            if (unmount(at, MNT_FORCE)) say("unmount %s, forced: %s", at, strerror(errno));
        }
    }
    sync();
}
#endif

// Asks the storage to write its cache out. F_FULLFSYNC is a request to a file
// system; a disk's own node takes DKIOCSYNCHRONIZECACHE, so ask both ways.
// Reading back can't tell whether it worked (the cache answers), so the answer
// goes into the log.
static void flush_storage(int fd) {
    struct stat s;
    if (fsync(fd)) say("flush: fsync: %s", strerror(errno));
    if (!fstat(fd, &s) && !S_ISREG(s.st_mode)) {
        if (ioctl(fd, SYNCHRONIZE_CACHE)) say("flush: DKIOCSYNCHRONIZECACHE: %s", strerror(errno));
        else say("flush: the storage wrote its cache out");
    }
    if (fcntl(fd, F_FULLFSYNC)) say("flush: F_FULLFSYNC: %s", strerror(errno));
}

// The GPT with the container's partition ending where the container now
// ends, and without the entries of `gone`: the backup first, then the
// primary, then read again. 0, or why not in `why`.
static int gpt_write(const layout *l, int64_t apfs_bytes, const int *gone, int ngone, char *why, size_t max) {
    uint32_t sector = l->sector;
    int fd = open(storage_path, O_RDWR);
    if (fd < 0) {
        // The raw device was refused: the block device of the same disk
        // (/dev/rdiskN -> /dev/diskN) is another way to it.
        char block_device[280] = "";
        const char *raw = strstr(storage_path, "/rdisk");
        if (raw) snprintf(block_device, sizeof block_device, "%.*s/%s", (int)(raw - storage_path), storage_path, raw + 2);
        say("%s for writing: %s%s%s", storage_path, strerror(errno), block_device[0] ? "; trying " : "", block_device);
        if (block_device[0]) fd = open(block_device, O_RDWR);
    }
    if (fd < 0) { snprintf(why, max, "The disk could not be opened to write the partition table: %s", strerror(errno)); return -1; }
    static uint8_t header[65536], backup[65536], table[128 * 128 + 65536], check[128 * 128 + 65536];
    raw_sector = sector;
    int bad = readat(fd, header, sector, sector) || memcmp(header, "EFI PART", 8);
    uint32_t hsize = le32(header + 12), entries = le32(header + 80), esize = le32(header + 84);
    uint64_t alternate = le64(header + 32), table_lba = le64(header + 72);
    size_t table_bytes = (size_t)entries * esize, padded = (table_bytes + sector - 1) / sector * sector;
    if (bad || hsize < 92 || hsize > 512 || esize != 128 || entries > 128 || readat(fd, table, padded, table_lba * sector)) {
        snprintf(why, max, "The partition table could not be read again.");
        close(fd);
        return -1;
    }
    uint8_t *e = table + (size_t)(l->parts[l->apfs].index - 1) * 128;
    put64(e + 40, le64(e + 32) + (uint64_t)apfs_bytes / sector - 1);
    for (int i = 0; i < ngone; i++) memset(table + (size_t)(gone[i] - 1) * 128, 0, 128);
    put32(header + 88, crc32(table, table_bytes));
    put32(header + 16, 0);
    put32(header + 16, crc32(header, hsize));
    // The backup header names itself and its own table.
    int has_backup = alternate > table_lba && alternate < l->blocks && !readat(fd, backup, sector, alternate * sector) && !memcmp(backup, "EFI PART", 8);
    if (has_backup) {
        uint64_t backup_table = le64(backup + 72);
        memcpy(backup, header, sector);
        put64(backup + 24, alternate);
        put64(backup + 32, 1);
        put64(backup + 72, backup_table);
        put32(backup + 16, 0);
        put32(backup + 16, crc32(backup, hsize));
        if (writeat(fd, table, padded, backup_table * sector) || writeat(fd, backup, sector, alternate * sector)) {
            snprintf(why, max, "Writing the backup partition table failed: %s", strerror(errno));
            close(fd);
            return -1;
        }
    } else say("no backup GPT at block %llu; the primary alone is written", (unsigned long long)alternate);
    if (writeat(fd, table, padded, table_lba * sector) || writeat(fd, header, sector, sector)) {
        snprintf(why, max, "Writing the partition table failed: %s", strerror(errno));
        close(fd);
        return -1;
    }
    flush_storage(fd);
    int same = !readat(fd, check, padded, table_lba * sector) && !memcmp(check, table, padded) && !readat(fd, check, sector, sector) && !memcmp(check, header, sector);
    close(fd);
    if (!same) { snprintf(why, max, "The partition table does not read back as written."); return -1; }
    say("GPT written: the container's partition is %lld bytes, %d entries removed%s", (long long)apfs_bytes, ngone, has_backup ? ", backup too" : "");
    return 0;
}

// How far a shrink is, read from the disk while Apple's resize call runs.
//
// APFS reports nothing through the call, but it writes a checkpoint every
// second or two as it works, and each one says where it is (measured on
// macOS's APFS, 2026-12-18, a second process reading the disk during one
// call):
// - the container's superblock names the range being cut off
//   (nx_blocked_out_prange) from the first checkpoint of the shrink to the
//   last; before and after it is empty. The container's size itself only
//   changes in the last one;
// - the space manager's free count falls as the blocks in that range are
//   moved below it, a 128 MiB chunk at a time.
// So what is to move is what is in use inside the range when it first
// appears (counted in the allocation bitmaps, which are current then), and
// what is moved is how far the free count has fallen since.
typedef struct {
    uint64_t range_start, range_count;  // 0, 0: no shrink is under way
    uint64_t free_at_start, to_move;    // blocks
} shrink_watch;

// The blocks in use from `start` on, by the allocation bitmaps of the space
// manager inspect() read last. -1 where they can't be read.
static int64_t used_from(uint64_t start) {
    const uint8_t *sm = space_manager;
    uint32_t block = space_block;
    if (!block) return -1;
    uint32_t cib_count = le32(sm + 64), cab_count = le32(sm + 68), addr_offset = le32(sm + 80);
    if (cab_count || !cib_count || addr_offset + 8ull * cib_count > block) return -1;
    int fd = open(storage_path, O_RDONLY);
    if (fd < 0) return -1;
    static uint8_t cib[65536], bitmap[65536];
    int64_t used = 0;
    for (uint32_t c = 0; c < cib_count; c++) {
        uint64_t at = le64(sm + addr_offset + 8ull * c);
        if (readat(fd, cib, block, container_base + at * block) || !apfs_valid(cib, block)) { close(fd); return -1; }
        uint32_t infos = le32(cib + 36);
        for (uint32_t i = 0; i < infos && 40 + 32ull * (i + 1) <= block; i++) {
            const uint8_t *ci = cib + 40 + 32 * i;
            uint64_t first = le64(ci + 8), bitmap_at = le64(ci + 24);
            uint32_t n = le32(ci + 16), free_ = le32(ci + 20);
            if (first + n <= start || free_ >= n) continue;
            // A chunk wholly in use has no bitmap; one wholly inside the
            // range is counted by its free count.
            if (first >= start) { used += n - free_; continue; }
            if (!bitmap_at) { used += (int64_t)(first + n - start); continue; }
            if (readat(fd, bitmap, block, container_base + bitmap_at * block)) { close(fd); return -1; }
            for (uint64_t k = start - first; k < n; k++) used += bitmap[k / 8] >> (k % 8) & 1;
        }
    }
    close(fd);
    return used;
}

// One look at the disk: the fraction of the shrink that is done, 0 to 1, or
// -1 while the disk shows none (not begun, over, or not readable just now:
// a checkpoint caught half written fails its checksum and is tried again).
static double shrink_fraction(shrink_watch *w) {
    static layout l;
    if (inspect(&l, 0)) return -1;
    uint64_t start = le64(nx_super + 1240), count = le64(nx_super + 1248), free_now = le64(space_manager + 72);
    if (!count) { w->range_count = 0; return -1; }
    if (w->range_start != start || w->range_count != count) {
        int64_t used = used_from(start);
        if (used < 0) return -1;
        w->range_start = start;
        w->range_count = count;
        w->free_at_start = free_now;
        w->to_move = (uint64_t)used;
        say("shrink: the range from block %llu (%llu blocks) is being cut off; %lld MiB in it to move", (unsigned long long)start,
            (unsigned long long)count, (long long)(w->to_move * space_block >> 20));
    }
    if (!w->to_move) return 1;
    double done = free_now < w->free_at_start ? (double)(w->free_at_start - free_now) / (double)w->to_move : 0;
    return done > 1 ? 1 : done;
}

#ifndef ORCHARD_TEST
// The size in bytes the kernel gives partition `bsd`; 0 where it can't be read.
static uint64_t partition_bytes(const char *bsd) {
    char path[48];
    uint32_t sector = 0;
    uint64_t blocks = 0;
    snprintf(path, sizeof path, "/dev/r%s", bsd);
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    if (ioctl(fd, GET_BLOCK_SIZE, &sector) || ioctl(fd, GET_BLOCK_COUNT, &blocks)) blocks = 0;
    close(fd);
    return blocks * sector;
}

// Asks the kernel to read the partition table again, as resize-apfs does
// (raf_reprobe_partitions): the disk's partition scheme, then its media.
static void reprobe_partitions(void) {
    // In IOKit on the device, but not in the iOS SDK.
    kern_return_t (*probe)(io_service_t, uint32_t) = (kern_return_t (*)(io_service_t, uint32_t))dlsym(RTLD_DEFAULT, "IOServiceRequestProbe");
    if (!probe) { say("reprobe: IOKit has no IOServiceRequestProbe here"); return; }
    io_service_t media = IOServiceGetMatchingService(MACH_PORT_NULL, IOBSDNameMatching(MACH_PORT_NULL, 0, disk));
    if (!media) { say("reprobe: no media for %s", disk); return; }
    io_iterator_t children = 0;
    kern_return_t scheme = -1;
    if (IORegistryEntryGetChildIterator(media, "IOService", &children) == KERN_SUCCESS) {
        io_object_t child;
        while ((child = IOIteratorNext(children))) {
            if (scheme == -1 && IOObjectConformsTo(child, "IOPartitionScheme")) scheme = probe(child, 0);
            IOObjectRelease(child);
        }
        IOObjectRelease(children);
    }
    kern_return_t whole = scheme == KERN_SUCCESS ? KERN_SUCCESS : probe(media, 0);
    IOObjectRelease(media);
    say("reprobe of %s: partition scheme 0x%x, media 0x%x", disk, scheme, whole);
}

// Grows the container into its partition, whose larger size is in the GPT
// already. 0, or why not in `why`: iOS then has its size as before, in a
// larger partition, and the same split asked for again goes on from there.
static int grow(int index, int64_t bytes, char *why, size_t max) {
    char bsd[32];
    snprintf(bsd, sizeof bsd, "%ss%d", disk, index);
    if (partition_bytes(bsd) < (uint64_t)bytes) {
        reprobe_partitions();
        for (int i = 0; i < 40 && partition_bytes(bsd) < (uint64_t)bytes; i++) usleep(250000);
    }
    uint64_t seen = partition_bytes(bsd);
    say("grow: the kernel gives %s %llu bytes, %lld are asked for", bsd, (unsigned long long)seen, (long long)bytes);
    if (seen < (uint64_t)bytes) {
        snprintf(why, max, "The partition is larger now, but this start does not see it yet. iOS is as it was; run the resize again to finish it.");
        return -1;
    }
    void *apfs = dlopen("/System/Library/PrivateFrameworks/APFS.framework/APFS", RTLD_LOCAL | RTLD_LAZY);
    int (*fn)(const char *, uint64_t) = apfs ? (int (*)(const char *, uint64_t))dlsym(apfs, "APFSContainerResize") : NULL;
    int status = fn ? fn(bsd, (uint64_t)bytes) : ENOSYS;
    say("APFSContainerResize(%s, %lld) to grow: %d", bsd, (long long)bytes, status);
    static layout now;
    if (!inspect(&now, 0) && now.capacity == bytes) return 0;
    kernel_said("the refused growth");
    snprintf(why, max, "iOS's APFS did not grow (status %d); it is %lld bytes, as before.", status, (long long)now.capacity);
    return -1;
}
#endif

// The split itself, in its own process.
static void split_work(const layout *l, int64_t bytes, const int *gone, int ngone) {
    char why[256] = "", pid[24];
    snprintf(pid, sizeof pid, "%d", getpid());
    operation_put("pid", pid);
    long long before = l->capacity;
    operation_remove("cancelled");
    operation_write("running", NULL, bytes, before, before);
    const part *a = &l->parts[l->apfs];
    static layout now;
#ifndef ORCHARD_TEST
    if (ready(a->index, why, sizeof why)) { operation_write("stopped", why, bytes, before, before); return; }
    if (bytes < l->capacity) {
        char bsd[32];
        snprintf(bsd, sizeof bsd, "%ss%d", disk, a->index);
        void *apfs = dlopen("/System/Library/PrivateFrameworks/APFS.framework/APFS", RTLD_LOCAL | RTLD_LAZY);
        int (*fn)(const char *, uint64_t) = apfs ? (int (*)(const char *, uint64_t))dlsym(apfs, "APFSContainerResize") : NULL;
        // One call for the whole shrink: nothing here watches a clock, as
        // iOS's watchdog does the app, so there is no reason for steps, and
        // every step costs time. The progress is APFS's own: a process
        // beside the call asks it (APFSContainerGetResizeProgress, a percent;
        // in the restore ramdisks of iOS 12, 15 and 17 alike) and writes it
        // where the installer reads it, as the container's size on the way
        // from where it was to where it goes. Where APFS doesn't answer,
        // the disk says how far it is (shrink_fraction).
        int (*asked)(const char *, uint32_t *) = apfs ? (int (*)(const char *, uint32_t *))dlsym(apfs, "APFSContainerGetResizeProgress") : NULL;
        // The step starts here, for the watcher's reports and the ones after.
        step_began = since_2001();
        pid_t watcher = fork();
        if (watcher == 0) {
            shrink_watch w = {0};
            double last = -1;
            int refused = 0, told = 0;
            for (;;) {
                usleep(500000);
                double done = -1;
                uint32_t percent = 0;
                if (asked && refused < 6) {
                    int status = asked(bsd, &percent);
                    if (!status && percent <= 100) {
                        done = percent / 100.0;
                        refused = 0;
                    } else if (++refused == 6) {
                        say("shrink: APFS gives no progress (status %d); reading it from the disk", status);
                    }
                }
                if (!told && (done >= 0 || !asked || refused >= 6)) {
                    told = 1;
                    say("shrink: progress from %s", done >= 0 ? "APFS" : "the disk");
                }
                if (done < 0 && (!asked || refused >= 6)) done = shrink_fraction(&w);
                if (done < 0 || done == last) continue;
                last = done;
                long long shown = before - (long long)((double)(before - bytes) * done);
                shown -= shown % 4096;
                // The size itself is the call's to report, at its end.
                if (shown <= bytes) shown = bytes + 4096;
                operation_write("running", NULL, bytes, before, shown);
            }
        }
        if (mounted_read_only) {
            char at[64];
            const int points[] = {1, 2, 3, 6};
            for (int i = 0; i < 4; i++) {
                snprintf(at, sizeof at, "%s/mnt%d", base, points[i]);
                if (!unmount(at, 0)) say("unmount %s before the resize: done", at);
                else if (errno != EINVAL && errno != ENOENT) say("unmount %s before the resize: %s", at, strerror(errno));
            }
        }
        struct timespec t0, t1;
        clock_gettime(CLOCK_MONOTONIC, &t0);
        int status = fn ? fn(bsd, (uint64_t)bytes) : ENOSYS;
        clock_gettime(CLOCK_MONOTONIC, &t1);
        if (watcher > 0) {
            kill(watcher, SIGKILL);
            usleep(200000);
        }
        say("APFSContainerResize(%s, %lld) from %lld: %d, %.1f s for %lld MiB", bsd, (long long)bytes, before, status,
            (double)(t1.tv_sec - t0.tv_sec) + (double)(t1.tv_nsec - t0.tv_nsec) / 1e9, (before - (long long)bytes) >> 20);
        if (inspect(&now, 0) || now.capacity != bytes) {
            // Nothing is half done: APFS either shrank the container or left it.
            if (!operation_remove("cancelled")) snprintf(why, sizeof why, "The resize was cancelled. iOS has its %lld bytes as before.", (long long)now.capacity);
            else {
                kernel_said("the refused shrink");
                // APFS's codes are the system's error numbers above 49152.
                char meaning[96] = "";
                if (status > 49152 && status < 49152 + 107) snprintf(meaning, sizeof meaning, ", system error %d: %s", status - 49152, strerror(status - 49152));
                snprintf(why, sizeof why, "iOS's APFS did not shrink the container (status %d%s); it is %lld bytes.", status, meaning, (long long)now.capacity);
            }
            operation_write("stopped", why, bytes, before, now.capacity ? now.capacity : before);
            return;
        }
    }
#else
    (void)a;
#endif
#ifndef ORCHARD_TEST
    release_volumes();
#endif
    if (gpt_write(l, bytes, gone, ngone, why, sizeof why) || inspect(&now, 0)) {
        operation_write("stopped", why[0] ? why : now.issue, bytes, before, now.capacity ? now.capacity : before);
        return;
    }
#ifndef ORCHARD_TEST
    if (bytes > now.capacity) {
        if (grow(a->index, bytes, why, sizeof why) || inspect(&now, 0)) {
            operation_write("stopped", why[0] ? why : now.issue, bytes, before, now.capacity ? now.capacity : before);
            return;
        }
    }
#endif
    operation_write("completed", NULL, bytes, before, now.capacity);
}

// The last sector iOS's partition may reach: the one before the first
// partition after it that is no Linux one (tvOS's recovery container), else
// the disk's last usable one.
static int64_t split_end(const layout *l) {
    int64_t after = l->parts[l->apfs].last, end = (int64_t)l->last_usable;
    for (int i = 0; i < l->count; i++)
        if (l->parts[i].first > after && !is_linux(l->parts[i].type) && l->parts[i].first - 1 < end) end = l->parts[i].first - 1;
    return end;
}

// {"split": {"apfs_bytes": N, "revision": "…", "replacing": ["…"]}}: checks
// as the engine does, then starts the work. 0, or why not in `why`.
static int split_start(const char *line, char *why, size_t max) {
    static layout l;
    static char store[4096];
    char revision[64] = "", *ids[32], current[256] = "";
    long long bytes = number(line, "apfs_bytes", -1);
    why[0] = 0;
    if (inspect(&l, 1)) { snprintf(why, max, "%s", l.issue); return -1; }
    operation_read("json", current, sizeof current);
    if (strstr(current, "\"status\":\"running\"")) { snprintf(why, max, "A split is running."); return -1; }
    if (text(line, "revision", revision, sizeof revision) || strcmp(revision, l.revision)) { snprintf(why, max, "Storage changed."); return -1; }
    const part *a = &l.parts[l.apfs];
    int64_t floor = l.minimum > l.allocated ? l.minimum : l.allocated, room = (split_end(&l) - a->first + 1) * (int64_t)l.sector;
    // A test: APFS itself is asked for less than the minimum it reports, and
    // answers for itself.
    if (boolean(line, "below_minimum")) {
        say("split: below APFS's reported minimum (%lld) on request; what is in use is %lld", (long long)l.minimum, (long long)l.allocated);
        floor = l.allocated;
    }
    if (bytes <= 0 || bytes % 4096 || bytes % l.sector || bytes > room || bytes < floor) {
        snprintf(why, max, "iOS cannot be resized to %lld bytes (between %lld and %lld).", bytes, (long long)floor, (long long)room);
        return -1;
    }
    // The Linux partitions right after the container, up to the first of
    // any other kind: exactly those must be named.
    int gone[32], ngone = 0, n = strings(line, "replacing", ids, 32, store, sizeof store);
    int64_t after = a->last;
    for (;;) {
        const part *next = NULL;
        for (int i = 0; i < l.count; i++)
            if (l.parts[i].first > after && (!next || l.parts[i].first < next->first)) next = &l.parts[i];
        if (!next || !is_linux(next->type) || ngone >= 32) break;
        gone[ngone++] = next->index;
        after = next->last;
        int named = 0;
        for (int i = 0; i < n; i++) if (!strcasecmp(ids[i], next->id)) named = 1;
        if (!named) { snprintf(why, max, "The partitions to replace are not the ones after iOS."); return -1; }
    }
    if ((n < 0 ? 0 : n) != ngone) { snprintf(why, max, "The partitions to replace are not the ones after iOS."); return -1; }
    pid_t child = fork();
    if (child < 0) { snprintf(why, max, "fork: %s", strerror(errno)); return -1; }
    if (child == 0) {
        setsid();
        split_work(&l, bytes, gone, ngone);
        _exit(0);
    }
    // The answer carries the operation: wait for its first report.
    for (int i = 0; i < 50; i++) {
        char said[8];
        if (operation_read("json", said, sizeof said) > 0) break;
        usleep(100000);
    }
    return 0;
}

#endif

// ---- the protocol -------------------------------------------------------

static char token[65];

static void read_token(void) {
    // The full program, started by the one in the ramdisk, is told it.
    const char *given = getenv("ORCHARD_TOKEN");
    if (given && strlen(given) == 64) { strlcpy(token, given, sizeof token); return; }
    int fd = open(self_path, O_RDONLY);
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

#ifndef ORCHARD_TEST
static void usb_up(const char *type, const char *serial, int force, int cycle);
#endif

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
        if (!hello && (!strcmp(name, "status") || !strcmp(name, "restart"))) {
            // Without the token, for an installer that did not start this
            // boot (another computer, or a run that ended): what runs here
            // and what a split is doing, and the way back to iOS. Nothing
            // that changes the storage. Whoever holds the cable can restart
            // the device by its buttons anyway.
            if (!strcmp(name, "restart")) {
                // A split that is running finishes first: a restart in the
                // middle of one is the only thing here that could do harm.
                buf op = {0};
                operation_json(&op);
                int running = op.p && strstr(op.p, "\"status\":\"running\"") != NULL;
                free(op.p);
                if (running) fail(fd, "A split is running.");
                else {
                    puts_(&b, "{\"ok\":{}}");
                    answer(fd, &b);
                    say("restarting (asked without the token)");
                    sync();
                    reboot(0);
                }
            } else {
                char id[32], dev[32];
                ecid(id, sizeof id);
                machine(dev, sizeof dev);
                putf(&b, "{\"ok\":{\"ramdisk\":true,\"ecid\":\"%s\",\"machine\":\"%s\",\"operation\":", id, dev);
                operation_json(&b);
                puts_(&b, "}}");
                answer(fd, &b);
            }
        } else if (!hello) {
            char given[80] = "";
            if (strcmp(name, "hello") || text(line, "token", given, sizeof given) || !token[0] || strcmp(given, token)) {
                say("refused a connection without the right hello");
                return;
            }
            hello = 1;
            char id[32], dev[32];
            ecid(id, sizeof id);
            machine(dev, sizeof dev);
            putf(&b, "{\"ok\":{\"protocol\":1,\"ecid\":\"%s\",\"machine\":\"%s\"", id, dev);
            if (ram_refused) putf(&b, ",\"ramError\":\"%s: %s\"", ram_bin, strerror(ram_refused));
#ifndef ORCHARD_SLOT
            // This program has the split: nothing more has to be put here.
            puts_(&b, ",\"split\":true");
#endif
            puts_(&b, "}}");
            say("hello from the computer (%s, ecid %s)", dev, id);
            answer(fd, &b);
        } else if (!strcmp(name, "ping")) {
            puts_(&b, "{\"ok\":{}}");
            answer(fd, &b);
        } else if (!strcmp(name, "log")) {
            puts_(&b, "{\"ok\":{\"text\":");
            int f = open(log_path, O_RDONLY);
            static char shared[LOG_MAX];
            off_t end = f < 0 ? -1 : lseek(f, 0, SEEK_END);
            ssize_t got = f < 0 ? -1 : pread(f, shared, LOG_MAX, end > LOG_MAX ? end - LOG_MAX : 0);
            if (f >= 0) close(f);
#ifndef ORCHARD_SLOT
            if (ram_refused) got = kept_read(log_path, shared, LOG_MAX);
#endif
            if (got > 0) putstr(&b, shared, (size_t)got);
            else putstr(&b, logbuf, loglen);
            puts_(&b, "}}");
            answer(fd, &b);
#ifndef ORCHARD_SLOT
#ifndef ORCHARD_TEST
        } else if (!strcmp(name, "kernel")) {
            // {"kernel": {}}: the kernel's own log, as it has it. Reads only.
            static char k[1 << 20];
            int got = proc_kmsgbuf(k, sizeof k);
            if (got < 0) fail(fd, "the kernel's log is not readable");
            else {
                puts_(&b, "{\"ok\":{\"text\":");
                putstr(&b, k, (size_t)got);
                puts_(&b, "}}");
                answer(fd, &b);
            }
#endif
        } else if (!strcmp(name, "list")) {
            // {"list": {"path": "/mnt7"}}: a folder's entries with kind, size
            // and time of change. Reads only.
            char path[512] = "", listing[65536];
            size_t n = 0;
            listing[0] = 0;
            DIR *d = text(line, "path", path, sizeof path) ? NULL : opendir(path);
            if (!d) fail(fd, "no such folder");
            else {
                struct dirent *e;
                while ((e = readdir(d)) && n + 700 < sizeof listing) {
                    char full[1024];
                    struct stat st = {0};
                    snprintf(full, sizeof full, "%s/%s", path, e->d_name);
                    lstat(full, &st);
                    n += (size_t)snprintf(listing + n, sizeof listing - n, "%c %12lld %lld %s\n", S_ISDIR(st.st_mode) ? 'd' : S_ISLNK(st.st_mode) ? 'l' : '-',
                                          (long long)st.st_size, (long long)st.st_mtime, e->d_name);
                }
                closedir(d);
                puts_(&b, "{\"ok\":{\"text\":");
                putstr(&b, listing, n);
                puts_(&b, "}}");
                answer(fd, &b);
            }
#endif
        } else if (!strcmp(name, "snapshot") || !strcmp(name, "remove_snapshot")) {
            static layout l;
            // APFS answers no question about the minimum while it resizes.
            char current[256] = "";
            operation_read("json", current, sizeof current);
            int running = strstr(current, "\"status\":\"running\"") != NULL, removed = 0;
            inspect(&l, !running);
#if !defined(ORCHARD_TEST) && !defined(ORCHARD_SLOT)
            // Nothing is mounted while APFS resizes.
            if (!l.issue[0] && !running) system_snapshot(l.parts[l.apfs].index);
            // {"remove_snapshot": {"name": "…", "revision": "…"}}: removes
            // the system snapshot the layout reported, then answers the
            // storage as it is without it.
            if (!strcmp(name, "remove_snapshot") && !l.issue[0]) {
                char snap[256] = "", revision[96] = "", why[256] = "";
                if (running) fail(fd, "The storage is being resized.");
                else if (text(line, "name", snap, sizeof snap) || text(line, "revision", revision, sizeof revision) || strcmp(revision, l.revision)) fail(fd, "Storage changed.");
                else if (remove_system_snapshot(snap, why, sizeof why)) fail(fd, why);
                else {
                    removed = 1;
                    inspect(&l, 1);
                    if (!l.issue[0]) system_snapshot(l.parts[l.apfs].index);
                    say("APFS minimum without the snapshot: %lld bytes", (long long)l.minimum);
                }
            }
#endif
            if (!strcmp(name, "remove_snapshot") && !removed) {
                if (l.issue[0]) fail(fd, l.issue);
#if defined(ORCHARD_TEST) || defined(ORCHARD_SLOT)
                else fail(fd, "This program removes no snapshot.");
#endif
            } else if (l.issue[0]) {
                say("layout: %s", l.issue);
                fail(fd, l.issue);
            } else {
                char dev[32];
                machine(dev, sizeof dev);
                puts_(&b, "{\"ok\":{\"layout\":");
                layout_json(&b, &l, dev);
                puts_(&b, ",\"operation\":");
                operation_json(&b);
                puts_(&b, ",\"ramdisk\":{\"sep\":");
                putstr(&b, sep_result, strlen(sep_result));
                puts_(&b, ",\"volumes\":");
                putstr(&b, data_result, strlen(data_result));
                puts_(&b, "}}}");
                answer(fd, &b);
            }
#ifndef ORCHARD_SLOT
        } else if (!strcmp(name, "prepare")) {
            // Mounts every volume read-only, starts the Secure Enclave with
            // the device's own firmware, mounts again what needed it.
            static layout l;
            if (inspect(&l, 0)) fail(fd, l.issue);
            else {
                prepare(l.parts[l.apfs].index);
                puts_(&b, "{\"ok\":{\"sep\":");
                putstr(&b, sep_result, strlen(sep_result));
                puts_(&b, ",\"volumes\":");
                putstr(&b, data_result, strlen(data_result));
                puts_(&b, "}}");
                answer(fd, &b);
            }
#endif
        } else if (!strcmp(name, "exec")) {
            // {"exec": {"argv": [...], "timeout": seconds}}: output and status.
            static char store[64 << 10];
            char *argv[256];
            int argc = strings(line, "argv", argv, 255, store, sizeof store);
            char path[1024];
            // A name found nowhere goes to toybox, once the computer put it.
            if (argc >= 1 && argc < 255 && resolve(argv[0], path, sizeof path) && !access(ram_toybox, X_OK)) {
                memmove(argv + 1, argv, argc * sizeof *argv);
                argv[0] = ram_toybox;
                argc++;
            }
            if (argc < 1) fail(fd, "exec takes argv, a non-empty array of strings");
            else if (resolve(argv[0], path, sizeof path)) fail(fd, "no such program here");
            else {
                argv[0] = path;
                argv[argc] = NULL;
                buf out = {0};
                int status = run_into((const char *const *)argv, (int)number(line, "timeout", 120), &out);
                say("exec %s: %d", path, status);
                putf(&b, "{\"ok\":{\"status\":%d,\"output\":", status);
                putstr(&b, out.p ? out.p : "", out.n);
                puts_(&b, "}}");
                answer(fd, &b);
                free(out.p);
            }
        } else if (!strcmp(name, "put")) {
            // {"put": {"path": ..., "data": base64, "append": bool, "mode": octal-as-number}}
            char path[1024];
            const char *data = field(line, "data");
            if (text(line, "path", path, sizeof path) || !data || *data != '"' || ram_path(path, sizeof path)) fail(fd, "put takes path and data");
            else {
                uint8_t *bytes = malloc(strlen(data));
                size_t n = b64_get(data + 1, bytes);
                int f = open(path, O_WRONLY | O_CREAT | (boolean(line, "append") ? O_APPEND : O_TRUNC), (mode_t)number(line, "mode", 0644));
                if (f < 0 || write(f, bytes, n) != (ssize_t)n) {
                    char why[1200];
                    snprintf(why, sizeof why, "%s: %s", path, strerror(errno));
                    fail(fd, why);
                } else {
                    fchmod(f, (mode_t)number(line, "mode", 0644));
                    puts_(&b, "{\"ok\":{}}");
                    answer(fd, &b);
                }
                if (f >= 0) close(f);
                free(bytes);
            }
        } else if (!strcmp(name, "get")) {
            // {"get": {"path": ..., "offset": n, "length": n}}: base64, at most 1 MiB.
            char path[1024];
            if (text(line, "path", path, sizeof path) || ram_path(path, sizeof path)) fail(fd, "get takes path");
            else {
                int f = open(path, O_RDONLY);
                long long want = number(line, "length", 1 << 20);
                if (want > (1 << 20) || want < 0) want = 1 << 20;
                uint8_t *bytes = malloc((size_t)want + 1);
                ssize_t n = f < 0 ? -1 : pread(f, bytes, (size_t)want, (off_t)number(line, "offset", 0));
                if (n < 0) fail(fd, strerror(errno));
                else {
                    struct stat st;
                    fstat(f, &st);
                    putf(&b, "{\"ok\":{\"size\":%lld,\"data\":\"", (long long)st.st_size);
                    b64_put(&b, bytes, (size_t)n);
                    puts_(&b, "\"}}");
                    answer(fd, &b);
                }
                if (f >= 0) close(f);
                free(bytes);
            }
#ifndef ORCHARD_SLOT
#ifndef ORCHARD_TEST
        } else if (!strcmp(name, "cancel")) {
            // {"cancel": {}}: asks APFS to give up the shrink that runs
            // (APFSCancelContainerResize). APFS then puts the container back
            // as it was and the resize call ends with an error (on macOS's
            // APFS, 2026-12-18: the size and the files as before, and a
            // later shrink runs normally). Nothing to cancel is no error.
            static layout l;
            if (inspect(&l, 0)) fail(fd, l.issue);
            else {
                char bsd[32];
                snprintf(bsd, sizeof bsd, "%ss%d", disk, l.parts[l.apfs].index);
                void *apfs = dlopen("/System/Library/PrivateFrameworks/APFS.framework/APFS", RTLD_LOCAL | RTLD_LAZY);
                int (*fn)(const char *) = apfs ? (int (*)(const char *))dlsym(apfs, "APFSCancelContainerResize") : NULL;
                // For the split's process: its call ending now is the person's doing.
                operation_put("cancelled", "");
                int status = fn ? fn(bsd) : ENOSYS;
                say("APFSCancelContainerResize(%s): %d", bsd, status);
                if (status) operation_remove("cancelled");
                if (status) fail(fd, "iOS's APFS did not take the cancel.");
                else {
                    puts_(&b, "{\"ok\":{}}");
                    answer(fd, &b);
                }
            }
#endif
        } else if (!strcmp(name, "progress")) {
            // {"progress": {}}: what the disk says of a shrink under way;
            // changes nothing. Each connection keeps its own baseline, so
            // ask on one connection from before the shrink on.
            static shrink_watch w;
            double done = shrink_fraction(&w);
            putf(&b, "{\"ok\":{\"fraction\":%.4f,\"rangeStart\":%llu,\"rangeBlocks\":%llu,\"toMoveBlocks\":%llu,\"freeBlocks\":%llu}}", done,
                 (unsigned long long)w.range_start, (unsigned long long)w.range_count, (unsigned long long)w.to_move,
                 (unsigned long long)le64(space_manager + 72));
            answer(fd, &b);
        } else if (!strcmp(name, "volumes")) {
            // {"volumes": {}}: every APFS volume the kernel has and what the
            // disk says of the container's; changes nothing.
            static layout l;
            if (inspect(&l, 0)) fail(fd, l.issue);
            else {
                puts_(&b, "{\"ok\":{\"volumes\":[");
#ifndef ORCHARD_TEST
                static apfs_volume v[32];
                int n = list_volumes(l.parts[l.apfs].index, v, 32, 1);
                for (int i = 0; i < n; i++) {
                    putf(&b, "%s{\"dev\":\"%s\",\"ours\":%s,\"index\":%d,\"role\":", i ? "," : "", v[i].dev, v[i].ours ? "true" : "false", v[i].index);
                    putstr(&b, v[i].role, strlen(v[i].role));
                    puts_(&b, ",\"name\":");
                    putstr(&b, v[i].name, strlen(v[i].name));
                    puts_(&b, ",\"registry\":");
                    putstr(&b, v[i].registry, strlen(v[i].registry));
                    puts_(&b, "}");
                }
#else
                static disk_volume d[32];
                int n = disk_volumes(d, 32);
                for (int i = 0; i < n; i++) {
                    putf(&b, "%s{\"index\":%d,\"role\":\"%s\",\"role_bits\":%u,\"used\":%llu,\"snapshots\":%llu,\"name\":", i ? "," : "", d[i].index, role_name(d[i].role), d[i].role,
                         (unsigned long long)d[i].used, (unsigned long long)d[i].snapshots);
                    putstr(&b, d[i].name, strlen(d[i].name));
                    puts_(&b, "}");
                }
#endif
                puts_(&b, "]}}");
                answer(fd, &b);
            }
#ifndef ORCHARD_SLOT
        } else if (!strcmp(name, "installed")) {
            // {"installed": {}}: the installed iOS's build and version, read
            // from its system volume; mounts that read-only and nothing else.
            char build[32] = "", version[32] = "";
#ifdef ORCHARD_TEST
            const char *root = getenv("ORCHARD_TEST_SYSTEM");
            int found = root && !system_version(root, build, sizeof build, version, sizeof version);
#else
            static layout l;
            int found = !inspect(&l, 0) && !installed_ios(l.parts[l.apfs].index, build, sizeof build, version, sizeof version);
#endif
            if (!found) fail(fd, "The installed iOS's version was not found on its volumes.");
            else {
                puts_(&b, "{\"ok\":{\"build\":");
                putstr(&b, build, strlen(build));
                puts_(&b, ",\"version\":");
                putstr(&b, version, strlen(version));
                puts_(&b, "}}");
                answer(fd, &b);
            }
#endif
        } else if (!strcmp(name, "spacemap")) {
            static layout l;
            buf map = {0};
            if (inspect(&l, 0)) fail(fd, l.issue);
            else if (spacemap(&map)) fail(fd, "the allocation bitmap could not be read");
            else {
                puts_(&b, "{\"ok\":");
                put(&b, map.p, map.n);
                puts_(&b, "}");
                answer(fd, &b);
            }
            free(map.p);
        } else if (!strcmp(name, "resize")) {
            // {"resize": {"bytes": N}}: Apple's APFSContainerResize on the
            // container's partition, then the container read again. The
            // GPT is left as it is.
            static layout l;
            long long bytes = number(line, "bytes", -1);
            if (inspect(&l, 1)) fail(fd, l.issue);
            else if (bytes <= 0 || bytes % 4096 || bytes > l.capacity) fail(fd, "resize takes bytes: a multiple of 4096, at most the container's size");
            else if (l.minimum > 0 && bytes < l.minimum && !number(line, "below_minimum", 0)) fail(fd, "below APFS's minimum size");
            else {
                char bsd[32];
                snprintf(bsd, sizeof bsd, "%ss%d", disk, l.parts[l.apfs].index);
                void *apfs = dlopen("/System/Library/PrivateFrameworks/APFS.framework/APFS", RTLD_LOCAL | RTLD_LAZY);
                int (*fn)(const char *, uint64_t) = apfs ? (int (*)(const char *, uint64_t))dlsym(apfs, "APFSContainerResize") : NULL;
                say("APFSContainerResize(%s, %lld) from %lld", bsd, bytes, (long long)l.capacity);
                int status = fn ? fn(bsd, (uint64_t)bytes) : ENOSYS;
                say("APFSContainerResize: %d (%s)", status, status ? strerror(status) : "ok");
                if (apfs) dlclose(apfs);
                static layout after;
                inspect(&after, 0);
                putf(&b, "{\"ok\":{\"status\":%d,\"before\":%lld,\"after\":%lld,\"allocated\":%lld}}", status, (long long)l.capacity,
                     (long long)after.capacity, (long long)after.allocated);
                answer(fd, &b);
            }
        } else if (!strcmp(name, "snapshots")) {
            // {"snapshots": {"path": "/mnt4"}}: the snapshots of the volume
            // mounted there (fs_snapshot_list), one name a line. Reads only.
            char path[512] = "";
            static char names[16384];
            if (text(line, "path", path, sizeof path)) fail(fd, "no such mounted volume");
            else {
                int err = snapshots_of(path, names, sizeof names);
                say("snapshots of %s: %s", path, err ? strerror(err) : "listed");
                if (err) fail(fd, strerror(err));
                else {
                    puts_(&b, "{\"ok\":{\"text\":");
                    putstr(&b, names, strlen(names));
                    puts_(&b, "}}");
                    answer(fd, &b);
                }
            }
        } else if (!strcmp(name, "snapshot_delete")) {
            // {"snapshot_delete": {"path": "/mnt4", "name": "..."}}: removes
            // one snapshot of the volume mounted (read-write) there. Can't be
            // undone. The test build for OrchardLinux/tools#399 (iOS 12).
            char path[512] = "", snap[256] = "";
            int fdir = (text(line, "path", path, sizeof path) || text(line, "name", snap, sizeof snap) || !snap[0] || strchr(snap, '/'))
                           ? -1 : open(path, O_RDONLY | O_DIRECTORY);
            if (fdir < 0) fail(fd, "snapshot_delete takes the path of a mounted volume and a snapshot name");
            else {
                int status = fs_snapshot_delete(fdir, snap, 0) ? errno : 0;
                close(fdir);
                say("fs_snapshot_delete(%s, %s): %d (%s)", path, snap, status, status ? strerror(status) : "ok");
                putf(&b, "{\"ok\":{\"status\":%d}}", status);
                answer(fd, &b);
            }
#endif
#ifndef ORCHARD_TEST
        } else if (!strcmp(name, "usb")) {
            // {"usb": {"type": "", "serial": "", "force": 0, "cycle": 0}}: the USB
            // configuration again, as the first process sets it at its start.
            char type[64] = "", serial[64] = "";
            text(line, "type", type, sizeof type);
            text(line, "serial", serial, sizeof serial);
            usb_up(type, serial, (int)number(line, "force", -1), (int)number(line, "cycle", 0));
            puts_(&b, "{\"ok\":{}}");
            answer(fd, &b);
#endif
        } else if (!strcmp(name, "split")) {
#ifdef ORCHARD_SLOT
            fail(fd, "The split's program is not on the device yet.");
#else
            char why[256];
            if (split_start(line, why, sizeof why)) fail(fd, why);
            else {
                puts_(&b, "{\"ok\":");
                operation_json(&b);
                puts_(&b, "}");
                answer(fd, &b);
            }
#endif
        } else if (!strcmp(name, "restart")) {
            puts_(&b, "{\"ok\":{}}");
            answer(fd, &b);
            say("restarting");
#ifndef ORCHARD_TEST
            for (int i = 2; i <= 7; i++) {
                char at[64];
                snprintf(at, sizeof at, "%s/mnt%d", base, i);
                unmount(at, MNT_FORCE);
            }
#endif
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

#ifndef ORCHARD_TEST
// ---- as the first process -------------------------------------------------
//
// Started by the kernel in place of launchd (palera1n's kernel patcher starts
// /cores/ploosh, with its small ramdisk mounted at /cores and the installed
// iOS system volume as the root): no launchd and no restore daemon runs, so
// what they would have done for us is done here. Apple's restore daemon
// brings USB up with the same IOKit calls.

typedef struct __IOUSBDeviceController *IOUSBDeviceControllerRef;
typedef struct __IOUSBDeviceDescription *IOUSBDeviceDescriptionRef;
extern IOUSBDeviceDescriptionRef IOUSBDeviceDescriptionCreateFromDefaults(CFAllocatorRef);
extern kern_return_t IOUSBDeviceControllerCreate(CFAllocatorRef, IOUSBDeviceControllerRef *);
extern kern_return_t IOUSBDeviceControllerSetDescription(IOUSBDeviceControllerRef, IOUSBDeviceDescriptionRef);
extern IOUSBDeviceDescriptionRef IOUSBDeviceDescriptionCreateFromControllerWithType(CFAllocatorRef, IOUSBDeviceControllerRef, CFStringRef);
extern void IOUSBDeviceDescriptionSetSerialString(IOUSBDeviceDescriptionRef, CFStringRef);
extern kern_return_t IOUSBDeviceControllerForceOffBus(IOUSBDeviceControllerRef, int);
extern kern_return_t IOUSBDeviceControllerGoOffAndOnBus(IOUSBDeviceControllerRef, uint32_t);

// 127.0.0.1 on lo0: the kernel's USB multiplexer hands a connection from the
// computer to a port on this address.
static void loopback_up(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq r;
    memset(&r, 0, sizeof r);
    strlcpy(r.ifr_name, "lo0", sizeof r.ifr_name);
    int got = ioctl(s, SIOCGIFFLAGS, &r);
    r.ifr_flags |= IFF_UP | IFF_RUNNING;
    int up = ioctl(s, SIOCSIFFLAGS, &r);
    struct ifaliasreq a;
    memset(&a, 0, sizeof a);
    strlcpy(a.ifra_name, "lo0", sizeof a.ifra_name);
    struct sockaddr_in *addr = (struct sockaddr_in *)&a.ifra_addr, *mask = (struct sockaddr_in *)&a.ifra_mask;
    addr->sin_len = mask->sin_len = sizeof *addr;
    addr->sin_family = mask->sin_family = AF_INET;
    addr->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    mask->sin_addr.s_addr = htonl(0xff000000);
    int set = ioctl(s, SIOCAIFADDR, &a);
    say("lo0: flags read %d, up %d, 127.0.0.1 %d%s%s", got, up, set, set ? ": " : "", set ? strerror(errno) : "");
    close(s);
}

// The USB configuration, with the calls Apple's restore daemon makes
// (restored_update: a description by type from the controller, the serial
// string, the description set, the bus). `type` names a configuration type of
// the system's USBDeviceConfiguration.plist, or is empty for its defaults;
// `force` is given to IOUSBDeviceControllerForceOffBus (0: on the bus), -1
// leaves it; `cycle` > 0 takes the device off the bus and on again after that
// many milliseconds.
static IOUSBDeviceControllerRef usb_controller;

static void usb_up(const char *type, const char *serial, int force, int cycle) {
    kern_return_t r = KERN_SUCCESS;
    for (int i = 0; !usb_controller && i < 20 && (r = IOUSBDeviceControllerCreate(kCFAllocatorDefault, &usb_controller)); i++) sleep(1);
    say("USB device controller: 0x%x", r);
    if (!usb_controller) return;
    IOUSBDeviceDescriptionRef description = NULL;
    if (type && type[0]) {
        CFStringRef name = CFStringCreateWithCString(kCFAllocatorDefault, type, kCFStringEncodingUTF8);
        description = IOUSBDeviceDescriptionCreateFromControllerWithType(kCFAllocatorDefault, usb_controller, name);
        CFRelease(name);
        say("USB description of type %s: %s", type, description ? "made" : "none");
    } else {
        description = IOUSBDeviceDescriptionCreateFromDefaults(kCFAllocatorDefault);
        say("USB description from the system's defaults: %s", description ? "made" : "none");
    }
    if (description) {
        if (serial && serial[0]) {
            CFStringRef text = CFStringCreateWithCString(kCFAllocatorDefault, serial, kCFStringEncodingUTF8);
            IOUSBDeviceDescriptionSetSerialString(description, text);
            CFRelease(text);
        }
        CFStringRef shown = CFCopyDescription((CFTypeRef)description);
        char line[900] = "";
        if (shown) { CFStringGetCString(shown, line, sizeof line, kCFStringEncodingUTF8); CFRelease(shown); }
        say("  %s", line);
        r = IOUSBDeviceControllerSetDescription(usb_controller, description);
        say("USB description set: 0x%x", r);
    }
    if (force >= 0) say("USB force off bus %d: 0x%x", force, IOUSBDeviceControllerForceOffBus(usb_controller, force));
    if (cycle > 0) say("USB off and on the bus after %d ms: 0x%x", cycle, IOUSBDeviceControllerGoOffAndOnBus(usb_controller, (uint32_t)cycle));
}

static void first_process(void) {
    int console = open("/dev/console", O_RDWR);
    if (console >= 0) { dup2(console, 0); dup2(console, 1); dup2(console, 2); if (console > 2) close(console); }
    // A restart ends every process with SIGTERM first; the kernel panics when
    // the first one ends ("initproc failed to start", J71b, 2026-12-05).
    signal(SIGTERM, SIG_IGN);
    base = "/cores";
    self_path = "/cores/ploosh";
    strlcpy(ram_dir, "/cores/mnt10", sizeof ram_dir);
    strlcpy(ram_bin, "/cores/mnt10/bin", sizeof ram_bin);
    strlcpy(ram_toybox, "/cores/mnt10/bin/toybox", sizeof ram_toybox);
    strlcpy(log_path, "/cores/mnt10/orchard.log", sizeof log_path);
    setenv("PATH", "/usr/bin:/bin:/usr/sbin:/sbin:/usr/libexec", 1);
    say("orchard-ramdisk is the first process; the root is the installed system volume");
    static const char *wanted[] = {"/sbin/mount_apfs", "/sbin/mount_tmpfs", "/usr/libexec/seputil", "/System/Library/AppleUSBDevice/USBDeviceConfiguration.plist",
                                   "/System/Library/Filesystems/apfs.fs/apfs.util", "/cores/mnt10", NULL};
    for (int i = 0; wanted[i]; i++) say("  %s: %s", wanted[i], access(wanted[i], F_OK) ? strerror(errno) : "there");
    void *apfs = dlopen("/System/Library/PrivateFrameworks/APFS.framework/APFS", RTLD_LOCAL | RTLD_LAZY);
    say("  Apple's APFS library: %s", apfs ? "loads" : dlerror());
    loopback_up();
    // The multiplexer's interface alone: all the computer's connection needs.
    // (The system's default description came out empty on the J71b.)
    usb_up("standardMuxOnly", "", 0, 0);
}

static void serve(int fd);

// The same protocol on the serial console, for when USB is not up: one
// process that answers there for as long as the system runs.
static void serve_console(void) {
    if (fork() != 0) return;
    // The parent's connection to the controller does not come along (the
    // usb request failed with 0x10000003 on the J71b): made again when asked.
    usb_controller = NULL;
    struct termios t;
    if (!tcgetattr(0, &t)) { cfmakeraw(&t); t.c_oflag |= OPOST | ONLCR; tcsetattr(0, TCSANOW, &t); }
    for (;;) { serve(0); sleep(1); }
}
#endif

// The full program, where the computer has put it: the one inside Apple's
// ramdisk has to fit the file it replaces there, so it hands each
// connection to this one, which has the split too.
int main(int argc, char **argv) {
    clock_gettime(CLOCK_MONOTONIC, &started);
#ifndef ORCHARD_TEST
    if (getpid() != 1) ram_choose();
#endif
    signal(SIGPIPE, SIG_IGN);
    signal(SIGCHLD, SIG_IGN);  // children are reaped by the kernel
    if (argc > 1 && !strcmp(argv[1], "--serve")) {
        read_token();
        serve(3);
        return 0;
    }
    int first = getpid() == 1;
#ifndef ORCHARD_TEST
    if (first) first_process();
#endif
    read_token();
#ifndef ORCHARD_TEST
    if (first) serve_console();
#endif
    say("orchard-ramdisk started%s", token[0] ? "" : " without a token: every connection is refused");
#ifndef ORCHARD_TEST
    // Apple's restore daemon gives up after a few minutes without a
    // computer driving a restore, and then writes logs to the Update
    // volume, sets NVRAM and reboots: stop it.
    int mib[3] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL};
    size_t size = 0;
    if (!sysctl(mib, 3, NULL, &size, NULL, 0)) {
        struct kinfo_proc *procs = malloc(size);
        if (procs && !sysctl(mib, 3, procs, &size, NULL, 0)) {
            for (size_t i = 0; i < size / sizeof *procs; i++) {
                if (!strncmp(procs[i].kp_proc.p_comm, "restored_", 9)) {
                    int r = kill(procs[i].kp_proc.p_pid, SIGKILL);
                    say("stopped %s (pid %d): %s", procs[i].kp_proc.p_comm, procs[i].kp_proc.p_pid, r ? strerror(errno) : "ok");
                }
            }
        }
        free(procs);
    }
    // A folder in RAM for what the computer puts (the ramdisk is read-only).
    const char *tmpfs[] = {"/sbin/mount_tmpfs", "-s", "268435456", ram_dir, NULL};
    int ram = run(tmpfs, 30);
    say("RAM folder %s: %s", ram_dir, ram == 0 ? "mounted" : "failed");
    if (ram) {
        // No tmpfs (iOS 12's ramdisk): the ramdisk itself is in RAM, so its
        // own folder does, once the root takes writes.
        const char *writable[] = {"/sbin/mount", "-u", "-w", "/", NULL};
        run(writable, 30);
        // What the kernel says of the root now (the tool's status is lost
        // where the kernel reaps children).
        struct statfs root;
        if (!statfs("/", &root)) say("the ramdisk's root (%s on %s) takes writes instead: %s", root.f_fstypename, root.f_mntfromname, root.f_flags & MNT_RDONLY ? "no" : "yes");
    }
    if (mkdir(ram_bin, 0755) && errno != EEXIST) ram_refused = errno;
    else if (access(ram_bin, W_OK)) ram_refused = errno;
    say("%s: %s", ram_bin, ram_refused ? strerror(ram_refused) : "takes files");
#ifndef ORCHARD_SLOT
    // From here on the log is kept in shared memory: with what was said so far.
    if (ram_refused) kept_write(log_path, logbuf, loglen, 0);
#endif
#endif
#ifdef ORCHARD_TEST
    // A test on the Mac of a ramdisk whose folder takes no files.
    if (getenv("ORCHARD_TEST_NO_FOLDER")) { ram_refused = EROFS; kept_write(log_path, logbuf, loglen, 0); }
#endif
    int *fds = NULL;
    size_t count = 0;
    // The first process has no launchd to ask.
    int err = first ? -1 : launch_activate_socket("ctrl", &fds, &count);
    if (err || !count) {
        // Started by hand: listen on the same port.
        say("no socket from launchd (%d); listening on 127.0.0.1:1082", err);
        int s = socket(AF_INET, SOCK_STREAM, 0);
        int one = 1;
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
        struct sockaddr_in a = {.sin_len = sizeof a, .sin_family = AF_INET, .sin_port = htons(1082)};
        a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        while (bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 1)) {
            // The first process never ends: the kernel panics when it does.
            if (!first) return 1;
            say("listening on 127.0.0.1:1082: %s", strerror(errno));
            sleep(5);
        }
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
            // Each connection in its own process: a command stuck in the
            // kernel (a mount of a volume without its keys) blocks only it.
            pid_t child = fork();
            if (child == 0) {
#ifdef ORCHARD_SLOT
                char full[96];
                snprintf(full, sizeof full, "%s/orchard-ramdisk", ram_bin);
                if (!access(full, X_OK) && dup2(c, 3) == 3) {
                    setenv("ORCHARD_TOKEN", token, 1);
                    setenv("ORCHARD_RAM", ram_dir, 1);
                    execl(full, full, "--serve", NULL);
                    say("%s did not start: %s", full, strerror(errno));
                }
#endif
                serve(c);
                _exit(0);
            }
            close(c);
        }
    }
}
