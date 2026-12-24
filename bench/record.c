/* Preloaded into a program, this writes down in $RECORD_LOG all it does to the
 * files below $RECORD_DIR, and what it says on its standard output, so that
 * hurt.py can work out what a power failure would have left on the disk.
 *
 * A record: kind, number of the file, place and length, then the bytes. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

enum { OPEN = 1, WRITE, SYNC, TRUNCATE, RENAME, UNLINK, SAY, NEW };
static int out = -1, ignore;
static const char *dir;
static char known[4096]; /* fds in the folder: 1 a file, 2 the folder */
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

#define REAL(name) static __typeof__(name) *real; if (!real) real = dlsym(RTLD_NEXT, #name)

static ssize_t put(int fd, const void *data, size_t len)
{
	REAL(write);
	return real(fd, data, len);
}

__attribute__((constructor)) static void begin(void)
{
	dir = getenv("RECORD_DIR");
	ignore = getenv("RECORD_NO_SYNC") != NULL;
	const char *log = getenv("RECORD_LOG");
	if (!dir || !log)
		return;
	REAL(open);
	out = real(log, O_WRONLY | O_CREAT | O_TRUNC, 0600);
	out = fcntl(out, F_DUPFD_CLOEXEC, 3000);
}

static void note(int64_t kind, int64_t fd, int64_t at, const void *data, int64_t len)
{
	int64_t head[4] = { kind, fd, at, len };
	if (out < 0)
		return;
	put(out, head, sizeof head);
	if (len)
		put(out, data, len);
}

static int in(const char *path) { return dir && !strncmp(path, dir, strlen(dir)); }

static int opened(int fd, const char *path, int flags, int there)
{
	if (fd < 0 || fd >= (int)sizeof known)
		return fd;
	known[fd] = 0;
	if (in(path)) {
		known[fd] = flags & O_DIRECTORY || !strcmp(path, dir) ? 2 : 1;
		struct stat s;
		if (known[fd] == 1 && !fstat(fd, &s) && S_ISDIR(s.st_mode))
			known[fd] = 2;
		if (known[fd] == 1) {
			note(there ? OPEN : NEW, fd, 0, path, strlen(path));
			if (flags & O_TRUNC)
				note(TRUNCATE, fd, 0, 0, 0);
		}
	}
	return fd;
}

#define OPENS(name)                                                                  \
	int name(const char *path, int flags, ...)                                   \
	{                                                                            \
		REAL(name);                                                          \
		va_list more;                                                        \
		va_start(more, flags);                                               \
		int mode = va_arg(more, int);                                        \
		va_end(more);                                                        \
		pthread_mutex_lock(&lock);                                           \
		int there = !access(path, F_OK);                                     \
		int fd = opened(real(path, flags, mode), path, flags, there);        \
		pthread_mutex_unlock(&lock);                                         \
		return fd;                                                           \
	}
OPENS(open)
OPENS(open64)

static int ours(int fd) { return fd >= 0 && fd < (int)sizeof known && known[fd]; }

ssize_t write(int fd, const void *data, size_t len)
{
	REAL(write);
	if (fd != 1 && !ours(fd))
		return real(fd, data, len);
	pthread_mutex_lock(&lock);
	off_t at = fd == 1 ? 0 : lseek(fd, 0, SEEK_CUR);
	ssize_t n = real(fd, data, len);
	if (n > 0)
		note(fd == 1 ? SAY : WRITE, fd, at, data, n);
	pthread_mutex_unlock(&lock);
	return n;
}

#define PWRITES(name)                                                                \
	ssize_t name(int fd, const void *data, size_t len, off_t at)                 \
	{                                                                            \
		REAL(name);                                                          \
		pthread_mutex_lock(&lock);                                           \
		ssize_t n = real(fd, data, len, at);                                 \
		if (n > 0 && ours(fd))                                               \
			note(WRITE, fd, at, data, n);                                \
		pthread_mutex_unlock(&lock);                                         \
		return n;                                                            \
	}
PWRITES(pwrite)
PWRITES(pwrite64)

#define TRUNCATES(name)                                                              \
	int name(int fd, off_t to)                                                   \
	{                                                                            \
		REAL(name);                                                          \
		pthread_mutex_lock(&lock);                                           \
		int result = real(fd, to);                                           \
		if (!result && ours(fd))                                             \
			note(TRUNCATE, fd, to, 0, 0);                                \
		pthread_mutex_unlock(&lock);                                         \
		return result;                                                       \
	}
TRUNCATES(ftruncate)
TRUNCATES(ftruncate64)

/* The disk of the machine it runs on need not wait. */
#define SYNCS(name)                                                                  \
	int name(int fd)                                                             \
	{                                                                            \
		pthread_mutex_lock(&lock);                                           \
		if (ours(fd) && !ignore)                                             \
			note(SYNC, known[fd] == 2 ? -1 : fd, 0, 0, 0);               \
		pthread_mutex_unlock(&lock);                                         \
		return 0;                                                            \
	}
SYNCS(fsync)
SYNCS(fdatasync)

int rename(const char *from, const char *to)
{
	REAL(rename);
	pthread_mutex_lock(&lock);
	int result = real(from, to);
	if (!result && in(from)) {
		char both[8192];
		size_t a = strlen(from) + 1, b = strlen(to);
		memcpy(both, from, a);
		memcpy(both + a, to, b);
		note(RENAME, 0, 0, both, a + b);
	}
	pthread_mutex_unlock(&lock);
	return result;
}

int unlink(const char *path)
{
	REAL(unlink);
	pthread_mutex_lock(&lock);
	int result = real(path);
	if (!result && in(path))
		note(UNLINK, 0, 0, path, strlen(path));
	pthread_mutex_unlock(&lock);
	return result;
}

int close(int fd)
{
	REAL(close);
	if (ours(fd)) {
		pthread_mutex_lock(&lock);
		known[fd] = 0;
		pthread_mutex_unlock(&lock);
	}
	return real(fd);
}
