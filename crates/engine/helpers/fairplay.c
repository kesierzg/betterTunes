/*
 * bt-fairplay: writes any encrypted Mach-O of an installed App Store app
 * (its executable, a framework or an extension), decrypted, to a file. Runs
 * as root on a jailbroken device where the app is authorized.
 *
 *   bt-fairplay .../X.app/Frameworks/Y.framework/Y OUTPUT
 *
 * Nothing is launched or loaded: the encrypted range is mapped from the file
 * and mremap_encrypted (what dyld calls for frameworks; iOS 8 and later)
 * has the kernel decrypt its pages as they're read. They are written straight
 * from the mapping, so memory use stays small, and a page the kernel can't
 * decrypt fails the write instead of crashing. Slices that can't be
 * decrypted are left as they are, with a message; the exit status is 0 when
 * at least one was decrypted or none was encrypted. The code signature no
 * longer matches the output: re-sign it.
 *
 * Built by build.sh for armv7.
 */
#include <errno.h>
#include <fcntl.h>
#include <mach-o/fat.h>
#include <mach-o/loader.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef SYS_mremap_encrypted
#define SYS_mremap_encrypted 489
#endif

static int in, out;
static off_t size;

static void die(const char *what) {
    fprintf(stderr, "bt-fairplay: %s: %s\n", what, strerror(errno));
    exit(1);
}

static int put(const uint8_t *from, size_t len, off_t at) {
    while (len > 0) {
        ssize_t n = pwrite(out, from, len > 0x10000 ? 0x10000 : len, at);
        if (n <= 0)
            return -1;
        from += n, len -= n, at += n;
    }
    return 0;
}

/* 1 decrypted, 0 not encrypted, -1 couldn't. */
static int slice(off_t base) {
    struct mach_header mh;
    if (pread(in, &mh, sizeof mh, base) != sizeof mh)
        return -1;
    if (mh.magic != MH_MAGIC && mh.magic != MH_MAGIC_64)
        return -1;
    off_t at = base + (mh.magic == MH_MAGIC_64 ? sizeof(struct mach_header_64) : sizeof mh);
    for (uint32_t i = 0; i < mh.ncmds; i++) {
        struct encryption_info_command c;
        if (pread(in, &c, sizeof c, at) != sizeof c || c.cmdsize < 8)
            return -1;
        if (c.cmd != LC_ENCRYPTION_INFO && c.cmd != LC_ENCRYPTION_INFO_64) {
            at += c.cmdsize;
            continue;
        }
        if (c.cryptid == 0 || c.cryptsize == 0)
            return 0;
        if (base + (off_t)c.cryptoff + c.cryptsize > size)
            return -1;
        /* mmap wants a page boundary (16 KB covers every device). */
        off_t start = base + c.cryptoff, page = start & ~(off_t)(getpagesize() - 1);
        size_t len = c.cryptsize + (size_t)(start - page);
        uint8_t *m = mmap(NULL, len, PROT_READ | PROT_EXEC, MAP_PRIVATE, in, page);
        if (m == MAP_FAILED) {
            fprintf(stderr, "bt-fairplay: mmap: %s\n", strerror(errno));
            return -1;
        }
        int r = syscall(SYS_mremap_encrypted, m, len, c.cryptid, (uint32_t)mh.cputype, (uint32_t)mh.cpusubtype);
        if (r != 0)
            fprintf(stderr, "bt-fairplay: mremap_encrypted: %s\n", strerror(errno));
        else if ((r = put(m + (start - page), c.cryptsize, start)) != 0)
            fprintf(stderr, "bt-fairplay: reading the decrypted code: %s\n", strerror(errno));
        munmap(m, len);
        if (r != 0) {
            /* Whole again, in case part was written. */
            static uint8_t buf[0x10000];
            for (off_t p = start, end = start + c.cryptsize; p < end;) {
                ssize_t n = pread(in, buf, end - p > (off_t)sizeof buf ? sizeof buf : (size_t)(end - p), p);
                if (n <= 0 || put(buf, n, p) != 0)
                    die("copy");
                p += n;
            }
            return -1;
        }
        uint32_t zero = 0;
        if (pwrite(out, &zero, 4, at + offsetof(struct encryption_info_command, cryptid)) != 4)
            die("write");
        return 1;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: bt-fairplay MACH-O OUTPUT\n");
        return 2;
    }
    if ((in = open(argv[1], O_RDONLY)) < 0)
        die(argv[1]);
    if ((out = open(argv[2], O_RDWR | O_CREAT | O_TRUNC, 0755)) < 0)
        die(argv[2]);
    struct stat st;
    if (fstat(in, &st) < 0)
        die("stat");
    size = st.st_size;
    static uint8_t buf[0x10000];
    for (off_t p = 0; p < size;) {
        ssize_t n = pread(in, buf, sizeof buf, p);
        if (n <= 0 || put(buf, n, p) != 0)
            die("copy");
        p += n;
    }
    uint32_t head[2 + 5 * 16];
    memset(head, 0, sizeof head);
    pread(in, head, sizeof head, 0);
    int done = 0, failed = 0;
    if (head[0] == FAT_CIGAM) {
        uint32_t n = __builtin_bswap32(head[1]);
        for (uint32_t i = 0; i < n && i < 16; i++) {
            int r = slice(__builtin_bswap32(head[2 + 5 * i + 2]));
            done += r > 0, failed += r < 0;
        }
    } else {
        int r = slice(0);
        done += r > 0, failed += r < 0;
    }
    fprintf(stderr, "bt-fairplay: %d decrypted, %d failed\n", done, failed);
    return failed && !done;
}
