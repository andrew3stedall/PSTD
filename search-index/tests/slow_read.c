/* Adds a delay to every read that the page cache cannot answer, to act like a network volume.
   With SLOW_READ_COUNT=FILE it also counts them in the first 8 bytes of FILE.
   gcc -O2 -shared -fPIC -o slow_read.so slow_read.c; SLOW_READ_US=570 LD_PRELOAD=./slow_read.so ... */
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

static long delay_us;
static unsigned long unused, *count = &unused;

__attribute__((constructor)) static void start(void)
{
    const char *delay = getenv("SLOW_READ_US"), *path = getenv("SLOW_READ_COUNT");
    delay_us = delay ? atol(delay) : 0;
    int fd = path ? open(path, O_RDWR) : -1;
    if (fd >= 0) {
        void *p = mmap(0, sizeof *count, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (p != MAP_FAILED)
            count = p;
        close(fd);
    }
}

ssize_t pread64(int fd, void *buf, size_t n, off64_t at)
{
    struct iovec v = {buf, n};
    ssize_t got = preadv2(fd, &v, 1, at, RWF_NOWAIT);
    if (got == (ssize_t)n)
        return got;
    __atomic_fetch_add(count, 1, __ATOMIC_RELAXED);
    if (delay_us > 0) {
        struct timespec t = {delay_us / 1000000, delay_us % 1000000 * 1000};
        nanosleep(&t, 0);
    }
    return syscall(SYS_pread64, fd, buf, n, at);
}

ssize_t pread(int fd, void *buf, size_t n, off_t at) __attribute__((alias("pread64")));
