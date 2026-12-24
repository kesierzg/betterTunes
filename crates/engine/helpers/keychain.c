/*
 * bt-keychain: a device's keychain passwords out and in, through
 * securityd (the keychain is encrypted with keys that never leave the
 * device, so its file can't simply be copied).
 *
 *   bt-keychain export > items.plist   every generic and internet password
 *                                      the signature's access groups reach,
 *                                      with its data, as a binary plist
 *   bt-keychain import < items.plist   adds them (or updates the password
 *                                      of one already there)
 *
 * What it may touch is decided by its keychain-access-groups entitlement:
 * bt signs it with the groups wanted (ldid -S) before each run. Runs as
 * root on a jailbroken device. Built by build.sh for armv7, iOS 6 and later.
 */
#include <CoreFoundation/CoreFoundation.h>
#include <Security/Security.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static CFDataRef read_all(int fd) {
    CFMutableDataRef d = CFDataCreateMutable(NULL, 0);
    UInt8 buf[65536];
    ssize_t n;
    while ((n = read(fd, buf, sizeof buf)) > 0)
        CFDataAppendBytes(d, buf, n);
    return d;
}

static int write_plist(CFPropertyListRef list) {
    CFErrorRef err = NULL;
    CFDataRef data = CFPropertyListCreateData(NULL, list, kCFPropertyListBinaryFormat_v1_0, 0, &err);
    if (!data)
        return -1;
    const UInt8 *p = CFDataGetBytePtr(data);
    CFIndex left = CFDataGetLength(data);
    while (left > 0) {
        ssize_t n = write(1, p, left);
        if (n <= 0)
            return -1;
        p += n;
        left -= n;
    }
    CFRelease(data);
    return 0;
}

/* A class name for messages (kSecClass values have no C string pointer). */
static const char *name_of(CFStringRef s) {
    static char buf[64];
    if (!s || !CFStringGetCString(s, buf, sizeof buf, kCFStringEncodingUTF8))
        return "?";
    return buf;
}

/* Takes out what a plist can't hold: from iOS 8 every item has an access
 * control object ("accc"), which made every item fail the plist check and
 * be left out. The protection class stays, in "pdmn". */
static void drop_non_plist(CFMutableDictionaryRef item) {
    CFIndex n = CFDictionaryGetCount(item);
    const void *keys[n > 0 ? n : 1], *vals[n > 0 ? n : 1];
    CFDictionaryGetKeysAndValues(item, keys, vals);
    for (CFIndex i = 0; i < n; i++) {
        CFTypeID t = CFGetTypeID(vals[i]);
        if (t != CFStringGetTypeID() && t != CFDataGetTypeID() && t != CFNumberGetTypeID()
            && t != CFBooleanGetTypeID() && t != CFDateGetTypeID() && t != CFArrayGetTypeID()
            && t != CFDictionaryGetTypeID())
            CFDictionaryRemoveValue(item, keys[i]);
    }
}

/* Every item of a class, with attributes and data; one by one through
 * persistent references where the system won't return data for a list. */
static void export_class(CFStringRef cls, CFMutableArrayRef out) {
    const void *keys[] = {kSecClass, kSecMatchLimit, kSecReturnAttributes, kSecReturnData};
    const void *vals[] = {cls, kSecMatchLimitAll, kCFBooleanTrue, kCFBooleanTrue};
    CFDictionaryRef q = CFDictionaryCreate(NULL, keys, vals, 4, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFTypeRef result = NULL;
    OSStatus st = SecItemCopyMatching(q, &result);
    CFRelease(q);
    if (st == errSecParam) {
        const void *k2[] = {kSecClass, kSecMatchLimit, kSecReturnAttributes, kSecReturnPersistentRef};
        const void *v2[] = {cls, kSecMatchLimitAll, kCFBooleanTrue, kCFBooleanTrue};
        q = CFDictionaryCreate(NULL, k2, v2, 4, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
        st = SecItemCopyMatching(q, &result);
        CFRelease(q);
        if (st == errSecSuccess && CFGetTypeID(result) == CFArrayGetTypeID()) {
            CFMutableArrayRef filled = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
            for (CFIndex i = 0; i < CFArrayGetCount(result); i++) {
                CFMutableDictionaryRef item = CFDictionaryCreateMutableCopy(NULL, 0, CFArrayGetValueAtIndex(result, i));
                CFTypeRef ref = CFDictionaryGetValue(item, kSecValuePersistentRef);
                if (ref) {
                    const void *k3[] = {kSecValuePersistentRef, kSecReturnData};
                    const void *v3[] = {ref, kCFBooleanTrue};
                    CFDictionaryRef q3 = CFDictionaryCreate(NULL, k3, v3, 2, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
                    CFTypeRef data = NULL;
                    if (SecItemCopyMatching(q3, &data) == errSecSuccess && data) {
                        CFDictionarySetValue(item, kSecValueData, data);
                        CFRelease(data);
                    }
                    CFRelease(q3);
                    CFDictionaryRemoveValue(item, kSecValuePersistentRef);
                }
                CFArrayAppendValue(filled, item);
                CFRelease(item);
            }
            CFRelease(result);
            result = filled;
        }
    }
    if (st == errSecItemNotFound) {
        fprintf(stderr, "bt-keychain: no %s items\n", name_of(cls));
        return;
    }
    if (st != errSecSuccess || !result || CFGetTypeID(result) != CFArrayGetTypeID()) {
        fprintf(stderr, "bt-keychain: reading %s items failed (%d)\n", name_of(cls), (int)st);
        return;
    }
    for (CFIndex i = 0; i < CFArrayGetCount(result); i++) {
        CFMutableDictionaryRef item = CFDictionaryCreateMutableCopy(NULL, 0, CFArrayGetValueAtIndex(result, i));
        CFDictionarySetValue(item, kSecClass, cls);
        drop_non_plist(item);
        /* Only what a plist can hold. */
        if (CFPropertyListIsValid(item, kCFPropertyListBinaryFormat_v1_0))
            CFArrayAppendValue(out, item);
        CFRelease(item);
    }
    CFRelease(result);
}

/* The attributes that say which item it is, for updating one that's there. */
static CFDictionaryRef primary_key(CFDictionaryRef item) {
    static CFStringRef genp[] = {CFSTR("class"), CFSTR("agrp"), CFSTR("acct"), CFSTR("svce"), NULL};
    static CFStringRef inet[] = {CFSTR("class"), CFSTR("agrp"), CFSTR("acct"), CFSTR("sdmn"), CFSTR("srvr"),
                                 CFSTR("ptcl"), CFSTR("atyp"), CFSTR("port"), CFSTR("path"), NULL};
    CFStringRef cls = CFDictionaryGetValue(item, kSecClass);
    CFStringRef *keys = cls && CFEqual(cls, kSecClassInternetPassword) ? inet : genp;
    CFMutableDictionaryRef q = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    for (int i = 0; keys[i]; i++) {
        CFTypeRef v = CFDictionaryGetValue(item, keys[i]);
        if (v)
            CFDictionarySetValue(q, keys[i], v);
    }
    return q;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "export")) {
        CFMutableArrayRef all = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
        export_class(kSecClassGenericPassword, all);
        export_class(kSecClassInternetPassword, all);
        fprintf(stderr, "bt-keychain: %ld items\n", (long)CFArrayGetCount(all));
        return write_plist(all) ? 1 : 0;
    }
    if (argc == 2 && !strcmp(argv[1], "import")) {
        CFDataRef data = read_all(0);
        CFPropertyListRef list = CFPropertyListCreateWithData(NULL, data, kCFPropertyListImmutable, NULL, NULL);
        if (!list || CFGetTypeID(list) != CFArrayGetTypeID()) {
            fprintf(stderr, "bt-keychain: the input isn't a list of items\n");
            return 1;
        }
        int added = 0, updated = 0, failed = 0;
        for (CFIndex i = 0; i < CFArrayGetCount(list); i++) {
            CFDictionaryRef item = CFArrayGetValueAtIndex(list, i);
            if (CFGetTypeID(item) != CFDictionaryGetTypeID())
                continue;
            OSStatus st = SecItemAdd(item, NULL);
            if (st == errSecSuccess) {
                added++;
                continue;
            }
            if (st == errSecDuplicateItem) {
                CFDictionaryRef q = primary_key(item);
                CFTypeRef pw = CFDictionaryGetValue(item, kSecValueData);
                const void *k[] = {kSecValueData};
                const void *v[] = {pw};
                CFDictionaryRef change = CFDictionaryCreate(NULL, k, v, pw ? 1 : 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
                st = SecItemUpdate(q, change);
                CFRelease(q);
                CFRelease(change);
                if (st == errSecSuccess) {
                    updated++;
                    continue;
                }
            }
            failed++;
            fprintf(stderr, "bt-keychain: item %ld not added (%d)\n", (long)i, (int)st);
        }
        fprintf(stderr, "bt-keychain: %d added, %d updated, %d failed\n", added, updated, failed);
        return failed ? 2 : 0;
    }
    fprintf(stderr, "usage: bt-keychain export > items.plist | import < items.plist\n");
    return 2;
}
