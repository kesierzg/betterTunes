# Third-party notices

`crates/core/src/hash58.rs` contains tables and an algorithm from libgpod's
`itdb_hash58.c` (<https://github.com/gtkpod/libgpod>), distributed under this
notice:

```
Copyright (C) 2007 Christophe Fergeau <teuf@gnome.org>

The code in this file is heavily based on the proof-of-concept code
written by wtbw

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.
3. The name of the author may not be used to endorse or promote
products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS OR
IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED.
IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING,
BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS
OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT
OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY
OF SUCH DAMAGE.


iTunes and iPod are trademarks of Apple

This product is not supported/written/published by Apple!
```

Rust dependencies are under their own licences (mostly MIT or Apache-2.0);
see `cargo tree` and each crate's metadata.

## rustunes

`crates/core/src/grappa.rs` (its constants and `crates/core/tests/fixtures/grappa-fixed-vectors.plist`),
`crates/core/src/atc.rs` and `crates/device/src/atc.rs` follow the protocol description and
signing calculation of rustunes (<https://github.com/fbiba/rustunes>), distributed under this notice:

```
MIT License

Copyright (c) 2026 Feim Biba

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

---

`crates/core/src/hash72.rs` reimplements the hash72 signature from libgpod's
`itdb_hash72.c`, and includes its AES key. The signing and extraction
functions there are:

```
Copyright (c) 2009 Chris Lee <clee@mg8.org>
licensed under the terms of the WTFPL <http://sam.zoy.org/wtfpl/>
```

and the rest of that file is Copyright (C) 2009 Chris Lee and Christophe
Fergeau, under the GNU Lesser General Public License 2.1 or later.

`crates/engine/src/itlp_library.sql` and the other database layouts in
`crates/engine/src/itlp.rs` come from libgpod's `itdb_sqlite_queries.h`
(Copyright (C) 2009 Nikias Bassen), and the way the databases are filled and
the iPhoneSortKey function follow its `itdb_sqlite.c`; both are under the GNU
Lesser General Public License 2.1 or later, whose terms allow them to be used
in betterTunes under the GPL 3.0 or later.
