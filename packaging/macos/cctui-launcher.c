/* Starts the cctui daemon as a child and stays its parent.
 *
 * macOS checks access to protected folders against the process launchd
 * started. This program is that process and its bytes never change, so one Full
 * Disk Access grant outlives every daemon update. It must therefore never exec
 * the daemon, nor disclaim responsibility for it.
 *
 * usage: cctui-launcher <daemon> [args...] */
#include <errno.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static volatile sig_atomic_t child;

static void forward(int sig) {
	int saved = errno;
	if (child > 0) kill((pid_t)child, sig);
	errno = saved;
}

int main(int argc, char **argv) {
	static const int signals[] = {SIGTERM, SIGINT, SIGHUP, SIGUSR1, SIGUSR2};
	const size_t count = sizeof signals / sizeof *signals;
	if (argc < 2) {
		fprintf(stderr, "usage: cctui-launcher <daemon> [args...]\n");
		return 64;
	}

	/* Blocked until the child is known, so an early signal is not lost. */
	sigset_t held, before;
	sigemptyset(&held);
	for (size_t i = 0; i < count; i++) sigaddset(&held, signals[i]);
	sigprocmask(SIG_BLOCK, &held, &before);

	struct sigaction action;
	memset(&action, 0, sizeof action);
	action.sa_handler = forward;
	action.sa_flags = SA_RESTART;
	for (size_t i = 0; i < count; i++) sigaction(signals[i], &action, NULL);

	posix_spawnattr_t attr;
	posix_spawnattr_init(&attr);
	posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF);
	posix_spawnattr_setsigmask(&attr, &before);
	posix_spawnattr_setsigdefault(&attr, &held);

	pid_t pid;
	int error = posix_spawn(&pid, argv[1], NULL, &attr, argv + 1, environ);
	posix_spawnattr_destroy(&attr);
	if (error != 0) {
		fprintf(stderr, "cctui-launcher: cannot start %s: %s\n", argv[1], strerror(error));
		return error == ENOENT ? 127 : 126;
	}
	child = pid;
	sigprocmask(SIG_SETMASK, &before, NULL);

	int status;
	while (waitpid(pid, &status, 0) < 0) {
		if (errno != EINTR) {
			fprintf(stderr, "cctui-launcher: waitpid: %s\n", strerror(errno));
			return 71;
		}
	}
	/* The pid may now belong to somebody else. */
	child = 0;
	return WIFSIGNALED(status) ? 128 + WTERMSIG(status) : WEXITSTATUS(status);
}
