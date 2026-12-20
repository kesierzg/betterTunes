#!/bin/sh
# Builds bt-decrypt, the helper `bt apps decrypt` copies to the device:
# armv7, iOS 6 and later, signed with ldid for task_for_pid. Needs Xcode's
# clang, an iOS SDK that still has armv7 (10.3 or older; SDK=path to it)
# and ldid. The built file is committed, so bt builds without these.
set -e
cd "$(dirname "$0")"
SDK=${SDK:-$HOME/theos/sdks/iPhoneOS10.3.sdk}
xcrun clang -target armv7-apple-ios6.0 -isysroot "$SDK" -Os -Wall -o bt-decrypt decrypt.c
ldid -Sentitlements.plist bt-decrypt
