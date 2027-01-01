/* Experimental, not offered to users: the first 32-bit ramdisk round. It
 * takes restored_external's place in Apple's restore ramdisk, prints to the
 * screen what each disk holds, mounts iOS's Data volume read-only and then
 * sleeps. Every disk is opened for reading only; nothing is written. */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int out = 1;
#define SAY(...) do { char l[256]; int n = snprintf(l, sizeof l, "orchard-probe: " __VA_ARGS__); \
	if (n > (int)sizeof l - 2) n = sizeof l - 2; l[n++] = '\n'; write(out, l, n); } while (0)

static uint32_t be32(const uint8_t *p) { return (uint32_t)p[0] << 24 | p[1] << 16 | p[2] << 8 | p[3]; }

/* Aligned for a raw disk with 8 KiB blocks. */
static uint8_t block[16384] __attribute__((aligned(16384)));

static void header(const char *path)
{
	int fd = open(path, O_RDONLY);
	if (fd < 0) { SAY("%s: open: %s", path, strerror(errno)); return; }
	ssize_t got = pread(fd, block, sizeof block, 0);
	close(fd);
	if (got < 1536) { SAY("%s: read %d: %s", path, (int)got, strerror(errno)); return; }
	const uint8_t *h = block + 1024;
	if (h[0] != 'H' || (h[1] != '+' && h[1] != 'X')) {
		SAY("%s: no HFS+ (%02x%02x)", path, h[0], h[1]);
		return;
	}
	SAY("%s: H%c attr %08x bs %u blocks %u free %u", path, h[1], be32(h + 4), be32(h + 40), be32(h + 44), be32(h + 48));
}

static void list(const char *path)
{
	DIR *d = opendir(path);
	if (!d) { SAY("%s: opendir: %s", path, strerror(errno)); return; }
	struct dirent *e;
	while ((e = readdir(d)))
		if (e->d_name[0] != '.')
			SAY("  %s/%s", path, e->d_name);
	closedir(d);
}

int main(void)
{
	int console = open("/dev/console", O_WRONLY);
	if (console >= 0)
		out = console;
	/* The flash driver publishes the disks after launchd has started us. */
	for (int i = 0; i < 30 && access("/dev/disk0s1s2", F_OK); i++)
		sleep(1);
	DIR *dev = opendir("/dev");
	struct dirent *e;
	while (dev && (e = readdir(dev)))
		if (!strncmp(e->d_name, "rdisk0", 6)) {
			char path[280];
			snprintf(path, sizeof path, "/dev/%s", e->d_name);
			header(path);
		}
	if (dev)
		closedir(dev);
	char *const argv[] = { "mount", "-t", "hfs", "-o", "ro", "/dev/disk0s1s2", "/mnt2", 0 };
	char *const env[] = { 0 };
	pid_t child;
	int status = -1, failed = posix_spawn(&child, "/sbin/mount", 0, 0, argv, env);
	if (!failed)
		waitpid(child, &status, 0);
	SAY("mount ro /dev/disk0s1s2: spawn %d status %04x", failed, status);
	if (!failed && status == 0) {
		list("/mnt2");
		list("/mnt2/mobile");
		SAY("Data is mounted read-only");
	}
	SAY("done; hold Home and Power to leave");
	for (;;)
		sleep(60);
}
