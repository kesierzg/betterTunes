#!/usr/bin/env python3
"""Rewrites a helper linked as armv7 for iOS 6 (entry point `start`, from
start-ios4.c) so iPhone OS 3 and 4 on armv6 run it: CPU subtype armv6,
LC_MAIN replaced by LC_UNIXTHREAD (pc at `_start`), and the minimum
version lowered to 3.0. Run before ldid signs it."""
import struct, sys

LC_SYMTAB = 0x2
LC_SEGMENT, LC_UNIXTHREAD, LC_MAIN, LC_VERSION_MIN_IPHONEOS = 0x1, 0x5, 0x80000028, 0x25
CPU_SUBTYPE_ARM_V6, ARM_THREAD_STATE, ARM_THREAD_STATE_COUNT = 6, 1, 17

path = sys.argv[1]
data = bytearray(open(path, "rb").read())
magic, cputype, subtype, ftype, ncmds, sizeofcmds, flags = struct.unpack_from("<7I", data, 0)
assert magic == 0xFEEDFACE and cputype == 12, "not a 32-bit ARM executable"
cmds, off, text_vm, entryoff, first_data, start = [], 28, None, None, len(data), None
for _ in range(ncmds):
    cmd, size = struct.unpack_from("<2I", data, off)
    body = bytes(data[off:off + size])
    if cmd == LC_SEGMENT:
        name = body[8:24].rstrip(b"\0")
        vmaddr, vmsize, fileoff, filesize = struct.unpack_from("<4I", body, 24)
        if name == b"__TEXT":
            text_vm = vmaddr
        nsects = struct.unpack_from("<I", body, 48)[0]
        for i in range(nsects):
            sect_off = struct.unpack_from("<I", body, 56 + 68 * i + 40)[0]
            if sect_off:
                first_data = min(first_data, sect_off)
    if cmd == LC_MAIN:
        entryoff = struct.unpack_from("<Q", body, 8)[0]
        regs = [0] * ARM_THREAD_STATE_COUNT
        body = None  # filled in once __TEXT's address is known
    elif cmd == LC_SYMTAB:
        symoff, nsyms, stroff = struct.unpack_from("<3I", body, 8)
        for i in range(nsyms):
            strx, ntype, _, _, value = struct.unpack_from("<IBBhI", data, symoff + 12 * i)
            end = data.index(b"\0", stroff + strx)
            if data[stroff + strx:end] == b"_start" and ntype & 0x0E == 0x0E:
                start = value
    elif cmd == LC_VERSION_MIN_IPHONEOS:
        body = body[:8] + struct.pack("<2I", 3 << 16, 3 << 16)
    cmds.append((cmd, body))
    off += size
assert entryoff is not None and start is not None, "no LC_MAIN or _start"
regs[15] = start  # pc: start-ios4.c's entry, not LC_MAIN's main
thread = struct.pack("<4I", LC_UNIXTHREAD, 16 + 4 * len(regs), ARM_THREAD_STATE, len(regs)) + struct.pack(f"<{len(regs)}I", *regs)
new = b"".join(thread if b is None else b for _, b in cmds)
assert 28 + len(new) <= first_data, "no room in the header"
struct.pack_into("<7I", data, 0, magic, cputype, CPU_SUBTYPE_ARM_V6, ftype, ncmds, len(new), flags)
data[28:28 + max(len(new), sizeofcmds)] = new.ljust(max(len(new), sizeofcmds), b"\0")
open(path, "wb").write(data)
