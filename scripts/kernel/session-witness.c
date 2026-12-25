// SPDX-License-Identifier: GPL-2.0
// Disposable guest only. Keep one shell and controlling PTY across faults.
#define _GNU_SOURCE
#include <fcntl.h>
#include <poll.h>
#include <pty.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static long long now_ms(void)
{
	struct timespec ts;

	if (clock_gettime(CLOCK_MONOTONIC, &ts))
		exit(2);
	return ts.tv_sec * 1000LL + ts.tv_nsec / 1000000;
}

static int exchange(int master, int seq)
{
	char expected[64], actual[64];
	int size = snprintf(expected, sizeof(expected), "reply-%d\n", seq);
	int received = 0;

	if (dprintf(master, "%d\n", seq) < 0)
		return -1;
	while (received < size) {
		ssize_t n = read(master, actual + received, size - received);

		if (n <= 0)
			return -1;
		received += n;
	}
	return memcmp(actual, expected, size);
}

int main(void)
{
	const char *phases[] = { "ready", "prepared", "occupied", "transition",
				 "active", "drained", "reported", "verified" };
	struct termios settings;
	int master, status, seq = 0;
	enum { count = sizeof(phases) / sizeof(phases[0]) };
	long long gaps[count] = { 0 }, delays[count] = { 0 };
	int replies[count] = { 0 };
	unsigned int phase = 0;
	long long start, previous, worst = 0, late = 0;
	pid_t child = forkpty(&master, NULL, NULL, NULL);

	if (child < 0)
		return 1;
	if (!child) {
		if (tcgetattr(0, &settings))
			_exit(2);
		settings.c_lflag &= ~ECHO;
		settings.c_oflag &= ~OPOST;
		if (tcsetattr(0, TCSANOW, &settings))
			_exit(2);
		execl("/bin/busybox", "busybox", "sh", "-c",
		      "kill -STOP $$; while read n; do echo reply-$n; done", NULL);
		_exit(2);
	}

	// Negative control. The stopped shell must produce no reply.
	alarm(5);
	struct pollfd probe = { .fd = master, .events = POLLIN };
	if (waitpid(child, &status, WUNTRACED) != child || !WIFSTOPPED(status) ||
	    dprintf(master, "0\n") != 2 || poll(&probe, 1, 200) != 0 ||
	    kill(child, SIGCONT))
		return 3;
	char initial[8];
	for (unsigned int i = 0; i < sizeof(initial); i++)
		if (read(master, &initial[i], 1) != 1)
			return 3;
	if (memcmp(initial, "reply-0\n", sizeof(initial)))
		return 3;
	alarm(0);
	start = previous = now_ms();
	while (phase < count) {
		int requested = !access(phases[phase], F_OK);
		long long due = start + 100LL * ++seq;
		struct timespec ts = { due / 1000, (due % 1000) * 1000000 };

		if (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &ts, NULL))
			return 4;
		alarm(5);
		if (exchange(master, seq))
			return 5;
		alarm(0);
		long long end = now_ms();
		if (end - previous > worst)
			worst = end - previous;
		if (end - due > late)
			late = end - due;
		if (end - previous > gaps[phase])
			gaps[phase] = end - previous;
		if (end - due > delays[phase])
			delays[phase] = end - due;
		replies[phase]++;
		previous = end;
		if (requested) {
			char ack[64];
			snprintf(ack, sizeof(ack), "%s.ok", phases[phase++]);
			int fd = open(ack, O_CREAT | O_EXCL | O_WRONLY, 0600);
			if (fd < 0 || close(fd))
				return 6;
		}
	}
	alarm(5);
	if (write(master, "\004", 1) != 1 || waitpid(child, &status, 0) != child ||
	    !WIFEXITED(status) || WEXITSTATUS(status))
		return 7;
	// Print after the last exchange to avoid serial overhead during faults.
	for (unsigned int i = 0; i < count; i++)
		printf("KTEST pty_until=%s replies=%d gap_ms=%lld late_ms=%lld\n",
		       phases[i], replies[i], gaps[i], delays[i]);
	printf("KTEST gate_s22_pty=PASS replies=%d worst_gap_ms=%lld max_late_ms=%lld phases=%u\n",
	       seq, worst, late, phase);
	return 0;
}
