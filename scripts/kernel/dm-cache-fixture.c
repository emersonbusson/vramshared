// SPDX-License-Identifier: GPL-2.0
// Guest-only cache worker and direct I/O control for the S22 scenario.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

struct frame {
	uint64_t id;
	uint64_t sector;
	uint64_t kind;
	unsigned char data[4096];
};

static int worker(void)
{
	struct frame msg, saved = { 0 };
	int fd = open("/dev/ramshared-cache", O_RDWR);
	int n = 0;

	if (fd < 0)
		return 1;
	for (;;) {
		if (read(fd, &msg, sizeof(msg)) != sizeof(msg)) {
			if (errno == EAGAIN)
				continue;
			return 2;
		}
		if (msg.kind == 1) {
			saved = msg;
			continue;
		}
		if (msg.kind != 2)
			return 3;
		memcpy(msg.data, saved.data, sizeof(msg.data));
		msg.kind = msg.sector == saved.sector ? 3 : 4;
		switch (++n) {
		case 2:
			msg.data[0] ^= 1;
			break;
		case 3:
			msg.kind = 4;
			break;
		case 4:
			usleep(60000);
			break;
		}
		if (n == 4) {
			if (write(fd, &msg, sizeof(msg)) >= 0 || errno != ESTALE)
				return 4;
			puts("KTEST gate_s22_late_reply=PASS");
			fflush(stdout);
		} else if (write(fd, &msg, sizeof(msg)) != sizeof(msg) &&
			   (n <= 4 || errno != ESTALE)) {
			return 5;
		}
	}
}

static int check(void)
{
	static unsigned char page[4096] __attribute__((aligned(4096)));
	static unsigned char expected[4096];
	int fd = open("/dev/dm-0", O_RDWR | O_DIRECT);
	int i;

	if (fd < 0)
		return 1;
	memset(expected, 0xa5, sizeof(expected));
	memcpy(page, expected, sizeof(page));
	if (pwrite(fd, page, sizeof(page), 4096) != sizeof(page))
		return 2;
	for (i = 0; i < 4; i++) {
		usleep(40000);
		memset(page, 0, sizeof(page));
		if (pread(fd, page, sizeof(page), 4096) != sizeof(page))
			return 3;
		if (memcmp(page, expected, sizeof(page)))
			return 4;
	}
	usleep(150000);
	return close(fd);
}

/* A stopped reader cannot help either read. The second read overlaps
 * an 8 KiB overwrite of a page that had a successful cache hit.
 */
static int stalled(void)
{
	static unsigned char buf[8192] __attribute__((aligned(4096)));
	static unsigned char expected[4096];
	int fd = open("/dev/dm-0", O_RDWR | O_DIRECT);

	if (fd < 0)
		return 1;
	memset(expected, 0xa5, sizeof(expected));
	if (pread(fd, buf, 4096, 4096) != 4096 ||
	    memcmp(buf, expected, sizeof(expected)))
		return 2;
	memset(buf, 0x76, sizeof(buf));
	if (pwrite(fd, buf, sizeof(buf), 0) != sizeof(buf))
		return 3;
	memset(buf, 0, sizeof(buf));
	memset(expected, 0x76, sizeof(expected));
	if (pread(fd, buf, 4096, 4096) != 4096 ||
	    memcmp(buf, expected, sizeof(expected)))
		return 4;
	return close(fd);
}

/* Simulate a heartbeat between channel reads. The first store must
 * survive. A newer write still owns the disk and invalidates that tag.
 */
static int between_reads(void)
{
	static unsigned char page[4096] __attribute__((aligned(4096)));
	unsigned char expected[4096];
	struct frame msg;
	int peer = open("/dev/ramshared-cache", O_RDWR);
	int fd = open("/dev/dm-0", O_RDWR | O_DIRECT);

	if (peer < 0 || fd < 0)
		return 1;
	memset(page, 0x17, sizeof(page));
	if (pwrite(fd, page, sizeof(page), 8192) != sizeof(page))
		return 2;
	memset(page, 0xc5, sizeof(page));
	if (pwrite(fd, page, sizeof(page), 8192) != sizeof(page))
		return 3;
	memset(page, 0, sizeof(page));
	memset(expected, 0xc5, sizeof(expected));
	if (pread(fd, page, sizeof(page), 8192) != sizeof(page) ||
	    memcmp(page, expected, sizeof(page)))
		return 4;
	memset(expected, 0x17, sizeof(expected));
	if (read(peer, &msg, sizeof(msg)) != sizeof(msg) ||
	    msg.kind != 1 || msg.sector != 16 ||
	    memcmp(msg.data, expected, sizeof(expected)))
		return 5;
	if (read(peer, &msg, sizeof(msg)) != -1 || errno != EAGAIN)
		return 6;
	/* Leave another store unread across close. A new owner must never
	 * consume a copy queued for its predecessor.
	 */
	if (pwrite(fd, page, sizeof(page), 8192) != sizeof(page) ||
	    close(peer))
		return 7;
	peer = open("/dev/ramshared-cache", O_RDWR);
	if (peer < 0 || read(peer, &msg, sizeof(msg)) != -1 || errno != EAGAIN)
		return 8;
	if (close(peer) || close(fd))
		return 9;
	return 0;
}

int main(int argc, char **argv)
{
	if (argc != 2 || access("/modules/dm-ramshared.ko", F_OK))
		return 1;
	if (!strcmp(argv[1], "between-reads"))
		return between_reads();
	if (!strcmp(argv[1], "worker"))
		return worker();
	if (!strcmp(argv[1], "check"))
		return check();
	if (!strcmp(argv[1], "stalled"))
		return stalled();
	return 1;
}
