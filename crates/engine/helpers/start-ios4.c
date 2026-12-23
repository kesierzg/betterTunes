/* Start code for helpers that run on iPhone OS 3 and 4 (armv6: iPhone
 * 3G, iPod touch 2G). Xcode no longer links for armv6 or for iOS before
 * 6, so a helper is built as ARM-mode armv7 code restricted to the ARM11
 * (-mcpu=arm1176jzf-s), entered here, and armv6.py rewrites its header:
 * the armv6 CPU type, and LC_UNIXTHREAD in place of LC_MAIN, which dyld
 * before iOS 6 doesn't know. The kernel starts a program like that with
 * argc, argv and envp on the stack and no crt1 to read them, so this does,
 * and sets the helper's environ (built with -Denviron=bt_environ).
 *
 * iPhone OS 4's mach_vm_* calls crash a 32-bit process (a bus error even
 * for an address that should just fail), so the helper's go to the 32-bit
 * vm_* ones here (built with -Dmach_vm_region=bt_vm_region
 * -Dmach_vm_read_overwrite=bt_vm_read_overwrite). */
#include <mach/mach.h>
#include <stdint.h>
#include <stdlib.h>

int main(int argc, char **argv);
char **bt_environ;

__attribute__((noreturn, used)) void bt_start(int argc, char **argv, char **envp) {
    bt_environ = envp;
    exit(main(argc, argv));
}

__attribute__((naked)) void start(void) {
    __asm__ volatile(
        "ldr r0, [sp]\n"          /* argc */
        "add r1, sp, #4\n"        /* argv */
        "add r2, r1, r0, lsl #2\n"
        "add r2, r2, #4\n"        /* envp: after argv's NULL */
        "bic sp, sp, #7\n"
        "b _bt_start\n");
}

kern_return_t bt_vm_region(vm_map_t task, uint64_t *addr, uint64_t *size, vm_region_flavor_t flavor,
                           vm_region_info_t info, mach_msg_type_number_t *count, mach_port_t *object) {
    vm_address_t a = (vm_address_t)*addr;
    vm_size_t s = 0;
    kern_return_t kr = vm_region_64(task, &a, &s, flavor, info, count, object);
    *addr = a;
    *size = s;
    return kr;
}

kern_return_t bt_vm_read_overwrite(vm_map_t task, uint64_t addr, uint64_t size, uint64_t data, uint64_t *got) {
    vm_size_t n = 0;
    kern_return_t kr = vm_read_overwrite(task, (vm_address_t)addr, (vm_size_t)size, (vm_address_t)data, &n);
    *got = n;
    return kr;
}
