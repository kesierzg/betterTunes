#!/bin/sh
# Builds the helpers bt copies to devices (armv7, iOS 6 and later):
# bt-decrypt for `bt apps decrypt`, signed with ldid for task_for_pid, and
# bt-keychain for passwords, which bt signs again before each run with
# the keychain groups it needs. Needs Xcode's
# clang, an iOS SDK that still has armv7 (10.3 or older; SDK=path to it)
# and ldid. -marm: the current linker drops the Thumb bit from the entry point,
# so a Thumb main dies at launch with an illegal instruction. The built file
# is committed, so bt builds without these.
set -e
cd "$(dirname "$0")"
SDK=${SDK:-$HOME/theos/sdks/iPhoneOS10.3.sdk}
xcrun clang -target armv7-apple-ios6.0 -isysroot "$SDK" -marm -Os -Wall -o bt-decrypt decrypt.c
ldid -Sentitlements.plist bt-decrypt
xcrun clang -target armv7-apple-ios6.0 -isysroot "$SDK" -marm -Os -Wall -Wno-deprecated-declarations -o bt-fairplay fairplay.c
ldid -Sentitlements.plist bt-fairplay
# The SDK's Security and CoreFoundation stubs read as the simulator's to
# the current linker, so stubs/ lists just what the helper uses.
xcrun clang -target armv7-apple-ios6.0 -isysroot "$SDK" -marm -Os -Wall -o bt-keychain keychain.c \
    stubs/Security.tbd stubs/CoreFoundation.tbd
ldid -S bt-keychain
