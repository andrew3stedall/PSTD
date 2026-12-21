/* Adds a delay to every read that the page cache cannot answer, to act like a network volume.
   gcc -O2 -shared -fPIC -o slow_read.so slow_read.c; SLOW_READ_US=570 LD_PRELOAD=./slow_read.so ... */
#define _GNU_SOURCE
#include <errno.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

static long delay_us = -1;

ssize_t pread64(int fd, void *buf, size_t n, off64_t at)
{
    struct iovec v = {buf, n};
    ssize_t got = preadv2(fd, &v, 1, at, RWF_NOWAIT);
    if (got == (ssize_t)n)
        return got;
    if (delay_us < 0) {
        const char *s = getenv("SLOW_READ_US");
        delay_us = s ? atol(s) : 570;
    }
    struct timespec t = {delay_us / 1000000, delay_us % 1000000 * 1000};
    nanosleep(&t, 0);
    return syscall(SYS_pread64, fd, buf, n, at);
}

ssize_t pread(int fd, void *buf, size_t n, off_t at) __attribute__((alias("pread64")));
