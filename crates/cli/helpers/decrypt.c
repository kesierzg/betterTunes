/*
 * bt-decrypt: writes an App Store app's executable, decrypted, to standard
 * output. Runs as root on a jailbroken device where the app launches (its
 * Apple ID is authorized there).
 *
 *   bt-decrypt /var/mobile/Applications/.../X.app/X > X.decrypted
 *
 * The app is started suspended, so none of its code runs: the kernel has
 * mapped the executable, and pages read from its memory come back
 * decrypted. The output is the slice the kernel loaded (a thin Mach-O),
 * with the encrypted range replaced and cryptid set to 0. Its code
 * signature no longer matches: re-sign it (ldid -S).
 *
 * Built by build.sh for armv7, iOS 6 and later.
 */
#include <errno.h>
#include <fcntl.h>
#include <mach-o/fat.h>
#include <mach-o/loader.h>
#include <mach/mach.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef POSIX_SPAWN_START_SUSPENDED
#define POSIX_SPAWN_START_SUSPENDED 0x0080
#endif

extern char **environ;
kern_return_t mach_vm_region(vm_map_t, uint64_t *, uint64_t *, vm_region_flavor_t,
                             vm_region_info_t, mach_msg_type_number_t *, mach_port_t *);
kern_return_t mach_vm_read_overwrite(vm_map_t, uint64_t, uint64_t, uint64_t, uint64_t *);

static pid_t child = 0;
static task_t child_task = MACH_PORT_NULL;

/* A task started suspended doesn't act on SIGKILL until it's resumed:
 * without task_resume it never exits and waitpid waits forever. The kill
 * is already pending, so none of the app's code runs. */
static void end_child(void) {
    if (child <= 0)
        return;
    kill(child, SIGKILL);
    if (child_task != MACH_PORT_NULL)
        task_resume(child_task);
    waitpid(child, NULL, 0);
    child = 0;
}

static void die(const char *what) {
    fprintf(stderr, "bt-decrypt: %s\n", what);
    end_child();
    exit(1);
}

static int read_task(task_t task, uint64_t addr, void *buf, uint64_t len) {
    /* In pieces: a fault on one page shouldn't lose the rest. */
    uint64_t done = 0;
    while (done < len) {
        uint64_t n = len - done > 0x10000 ? 0x10000 : len - done, got = 0;
        if (mach_vm_read_overwrite(task, addr + done, n, (uint64_t)(uintptr_t)buf + done, &got) != KERN_SUCCESS || got != n)
            return -1;
        done += n;
    }
    return 0;
}

static uint32_t swap(uint32_t v, int big) {
    return big ? __builtin_bswap32(v) : v;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: bt-decrypt EXECUTABLE > OUTPUT\n");
        return 2;
    }
    const char *path = argv[1];

    /* The whole file. */
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        die(strerror(errno));
    struct stat st;
    if (fstat(fd, &st) < 0 || st.st_size < 4096)
        die("not an executable");
    uint8_t *file = malloc(st.st_size);
    if (!file)
        die("out of memory");
    for (off_t got = 0; got < st.st_size;) {
        ssize_t n = read(fd, file + got, st.st_size - got);
        if (n <= 0)
            die("can't read the executable");
        got += n;
    }
    close(fd);

    /* Started suspended. */
    posix_spawnattr_t attr;
    posix_spawnattr_init(&attr);
    posix_spawnattr_setflags(&attr, POSIX_SPAWN_START_SUSPENDED);
    char *args[] = {(char *)path, NULL};
    int err = posix_spawn(&child, path, NULL, &attr, args, environ);
    if (err)
        die(strerror(err));
    task_t task;
    if (task_for_pid(mach_task_self(), child, &task) != KERN_SUCCESS)
        die("task_for_pid refused (not root, or not signed with its entitlements)");
    child_task = task;

    /* The main executable: the first MH_EXECUTE header in its memory. */
    uint64_t addr = 0, size = 0, base = 0;
    struct mach_header head;
    for (;;) {
        vm_region_basic_info_data_64_t info;
        mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64;
        mach_port_t object;
        if (mach_vm_region(task, &addr, &size, VM_REGION_BASIC_INFO_64, (vm_region_info_t)&info, &count, &object) != KERN_SUCCESS)
            die("the executable isn't in the app's memory");
        if (read_task(task, addr, &head, sizeof head) == 0 && head.magic == MH_MAGIC && head.filetype == MH_EXECUTE) {
            base = addr;
            break;
        }
        addr += size;
    }

    /* Which slice of the file that is. */
    uint64_t slice = 0, slice_size = st.st_size;
    uint32_t magic = *(uint32_t *)file;
    if (magic == FAT_MAGIC || magic == FAT_CIGAM) {
        int big = magic == FAT_CIGAM;
        struct fat_header *fh = (struct fat_header *)file;
        struct fat_arch *fa = (struct fat_arch *)(fh + 1);
        uint32_t n = swap(fh->nfat_arch, big), i;
        for (i = 0; i < n; i++) {
            if ((cpu_type_t)swap(fa[i].cputype, big) == head.cputype &&
                (cpu_subtype_t)swap(fa[i].cpusubtype, big) == head.cpusubtype) {
                slice = swap(fa[i].offset, big);
                slice_size = swap(fa[i].size, big);
                break;
            }
        }
        if (i == n)
            die("the loaded slice isn't in the file");
    } else if (magic != MH_MAGIC) {
        die("not a 32-bit executable (64-bit apps aren't handled)");
    }
    if (slice + slice_size > (uint64_t)st.st_size)
        die("a slice runs past the end of the file");
    uint8_t *mach = file + slice;

    /* Its encryption info, from the file's own header. */
    struct mach_header *mh = (struct mach_header *)mach;
    if (mh->magic != MH_MAGIC || mh->sizeofcmds + sizeof *mh > slice_size)
        die("the slice isn't a 32-bit Mach-O");
    struct encryption_info_command *enc = NULL;
    uint8_t *lc = mach + sizeof *mh;
    for (uint32_t i = 0; i < mh->ncmds; i++) {
        struct load_command *c = (struct load_command *)lc;
        if (c->cmdsize < sizeof *c || lc + c->cmdsize > mach + sizeof *mh + mh->sizeofcmds)
            die("bad load commands");
        if (c->cmd == LC_ENCRYPTION_INFO)
            enc = (struct encryption_info_command *)c;
        lc += c->cmdsize;
    }
    if (enc && enc->cryptid != 0) {
        if ((uint64_t)enc->cryptoff + enc->cryptsize > slice_size)
            die("the encrypted range runs past the slice");
        if (read_task(task, base + enc->cryptoff, mach + enc->cryptoff, enc->cryptsize) != 0)
            die("couldn't read the decrypted code");
        enc->cryptid = 0;
        fprintf(stderr, "bt-decrypt: decrypted %u bytes\n", enc->cryptsize);
    } else {
        fprintf(stderr, "bt-decrypt: not encrypted\n");
    }
    end_child();

    for (uint64_t done = 0; done < slice_size;) {
        ssize_t n = write(1, mach + done, slice_size - done);
        if (n <= 0)
            die("can't write the output");
        done += n;
    }
    return 0;
}
