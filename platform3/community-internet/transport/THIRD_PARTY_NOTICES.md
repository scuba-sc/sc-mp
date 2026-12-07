# Route B dependency notices

The Route B source is GPL-3.0-only. This inventory describes the registry
packages pinned by `Cargo.lock`, including transitive, build, platform-specific
and test-only packages. The version links identify the exact upstream packages;
the packages retain their original licence and copyright notices. This draft
ships no vendored dependencies or prebuilt distribution.

The transport uses Quinn for QUIC and rustls with ring for TLS 1.3. ring
includes ISC and Apache-2.0 material; preserve those notices and its BoringSSL
and once_cell attributions in any binary package. `rcgen` generates local
certificates for the development probe only. The inventory rows preserve the
upstream licence expressions, including legacy `MIT/Apache-2.0` notation.

## `(MIT OR Apache-2.0) AND Unicode-3.0`

- [unicode-ident 1.0.27](https://crates.io/crates/unicode-ident/1.0.27)

## `Apache-2.0 AND ISC`

- [ring 0.17.14](https://crates.io/crates/ring/0.17.14)

## `Apache-2.0 OR ISC OR MIT`

- [rustls 0.23.48](https://crates.io/crates/rustls/0.23.48)

## `Apache-2.0 OR MIT`

- [autocfg 1.5.1](https://crates.io/crates/autocfg/1.5.1)
- [pin-project-lite 0.2.19](https://crates.io/crates/pin-project-lite/0.2.19)
- [rustc-hash 2.1.4](https://crates.io/crates/rustc-hash/2.1.4)
- [zeroize 1.9.2](https://crates.io/crates/zeroize/1.9.2)

## `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT`

- [wasi 0.11.1+wasi-snapshot-preview1](https://crates.io/crates/wasi/0.11.1+wasi-snapshot-preview1)

## `BSD-3-Clause`

- [subtle 2.6.1](https://crates.io/crates/subtle/2.6.1)

## `ISC`

- [rustls-webpki 0.103.17](https://crates.io/crates/rustls-webpki/0.103.17)
- [untrusted 0.9.0](https://crates.io/crates/untrusted/0.9.0)

## `MIT`

- [bytes 1.12.2](https://crates.io/crates/bytes/1.12.2)
- [cfg_aliases 0.2.2](https://crates.io/crates/cfg_aliases/0.2.2)
- [data-encoding 2.11.1](https://crates.io/crates/data-encoding/2.11.1)
- [generic-array 0.14.7](https://crates.io/crates/generic-array/0.14.7)
- [mio 1.2.5](https://crates.io/crates/mio/1.2.5)
- [nom 7.1.3](https://crates.io/crates/nom/7.1.3)
- [pem 3.0.6](https://crates.io/crates/pem/3.0.6)
- [slab 0.4.12](https://crates.io/crates/slab/0.4.12)
- [synstructure 0.13.2](https://crates.io/crates/synstructure/0.13.2)
- [tokio 1.54.1](https://crates.io/crates/tokio/1.54.1)
- [tokio-macros 2.7.2](https://crates.io/crates/tokio-macros/2.7.2)
- [tracing 0.1.44](https://crates.io/crates/tracing/0.1.44)
- [tracing-core 0.1.36](https://crates.io/crates/tracing-core/0.1.36)
- [zmij 1.0.23](https://crates.io/crates/zmij/1.0.23)

## `MIT OR Apache-2.0`

- [asn1-rs 0.7.2](https://crates.io/crates/asn1-rs/0.7.2)
- [asn1-rs-derive 0.6.0](https://crates.io/crates/asn1-rs-derive/0.6.0)
- [base64 0.22.1](https://crates.io/crates/base64/0.22.1)
- [block-buffer 0.10.4](https://crates.io/crates/block-buffer/0.10.4)
- [bumpalo 3.20.4](https://crates.io/crates/bumpalo/3.20.4)
- [cc 1.13.0](https://crates.io/crates/cc/1.13.0)
- [cfg-if 1.0.5](https://crates.io/crates/cfg-if/1.0.5)
- [chacha20 0.10.2](https://crates.io/crates/chacha20/0.10.2)
- [cpufeatures 0.2.17](https://crates.io/crates/cpufeatures/0.2.17)
- [cpufeatures 0.3.1](https://crates.io/crates/cpufeatures/0.3.1)
- [crypto-common 0.1.7](https://crates.io/crates/crypto-common/0.1.7)
- [der-parser 10.0.0](https://crates.io/crates/der-parser/10.0.0)
- [deranged 0.5.9](https://crates.io/crates/deranged/0.5.9)
- [digest 0.10.7](https://crates.io/crates/digest/0.10.7)
- [displaydoc 0.2.7](https://crates.io/crates/displaydoc/0.2.7)
- [errno 0.3.15](https://crates.io/crates/errno/0.3.15)
- [find-msvc-tools 0.1.17](https://crates.io/crates/find-msvc-tools/0.1.17)
- [futures-core 0.3.34](https://crates.io/crates/futures-core/0.3.34)
- [futures-task 0.3.34](https://crates.io/crates/futures-task/0.3.34)
- [futures-util 0.3.34](https://crates.io/crates/futures-util/0.3.34)
- [getrandom 0.2.17](https://crates.io/crates/getrandom/0.2.17)
- [getrandom 0.4.4](https://crates.io/crates/getrandom/0.4.4)
- [hex 0.4.3](https://crates.io/crates/hex/0.4.3)
- [hmac 0.12.1](https://crates.io/crates/hmac/0.12.1)
- [itoa 1.0.19](https://crates.io/crates/itoa/1.0.19)
- [js-sys 0.3.107](https://crates.io/crates/js-sys/0.3.107)
- [lazy_static 1.5.1](https://crates.io/crates/lazy_static/1.5.1)
- [libc 0.2.191](https://crates.io/crates/libc/0.2.191)
- [num-bigint 0.4.8](https://crates.io/crates/num-bigint/0.4.8)
- [num-conv 0.2.2](https://crates.io/crates/num-conv/0.2.2)
- [num-integer 0.1.47](https://crates.io/crates/num-integer/0.1.47)
- [num-traits 0.2.19](https://crates.io/crates/num-traits/0.2.19)
- [oid-registry 0.8.1](https://crates.io/crates/oid-registry/0.8.1)
- [once_cell 1.21.4](https://crates.io/crates/once_cell/1.21.4)
- [powerfmt 0.2.1](https://crates.io/crates/powerfmt/0.2.1)
- [proc-macro2 1.0.107](https://crates.io/crates/proc-macro2/1.0.107)
- [quinn 0.11.12](https://crates.io/crates/quinn/0.11.12)
- [quinn-proto 0.11.19](https://crates.io/crates/quinn-proto/0.11.19)
- [quinn-udp 0.5.16](https://crates.io/crates/quinn-udp/0.5.16)
- [quote 1.0.47](https://crates.io/crates/quote/1.0.47)
- [rand 0.10.4](https://crates.io/crates/rand/0.10.4)
- [rand_core 0.10.1](https://crates.io/crates/rand_core/0.10.1)
- [rand_pcg 0.10.3](https://crates.io/crates/rand_pcg/0.10.3)
- [rcgen 0.13.2](https://crates.io/crates/rcgen/0.13.2)
- [rustls-pki-types 1.16.0](https://crates.io/crates/rustls-pki-types/1.16.0)
- [rustversion 1.0.23](https://crates.io/crates/rustversion/1.0.23)
- [serde 1.0.229](https://crates.io/crates/serde/1.0.229)
- [serde_core 1.0.229](https://crates.io/crates/serde_core/1.0.229)
- [serde_derive 1.0.229](https://crates.io/crates/serde_derive/1.0.229)
- [serde_json 1.0.157](https://crates.io/crates/serde_json/1.0.157)
- [sha2 0.10.9](https://crates.io/crates/sha2/0.10.9)
- [shlex 2.0.1](https://crates.io/crates/shlex/2.0.1)
- [signal-hook-registry 1.4.9](https://crates.io/crates/signal-hook-registry/1.4.9)
- [socket2 0.6.5](https://crates.io/crates/socket2/0.6.5)
- [syn 2.0.119](https://crates.io/crates/syn/2.0.119)
- [syn 3.0.10](https://crates.io/crates/syn/3.0.10)
- [thiserror 2.0.21](https://crates.io/crates/thiserror/2.0.21)
- [thiserror-impl 2.0.21](https://crates.io/crates/thiserror-impl/2.0.21)
- [time 0.3.55](https://crates.io/crates/time/0.3.55)
- [time-core 0.1.9](https://crates.io/crates/time-core/0.1.9)
- [time-macros 0.2.32](https://crates.io/crates/time-macros/0.2.32)
- [typenum 1.20.1](https://crates.io/crates/typenum/1.20.1)
- [wasm-bindgen 0.2.130](https://crates.io/crates/wasm-bindgen/0.2.130)
- [wasm-bindgen-macro 0.2.130](https://crates.io/crates/wasm-bindgen-macro/0.2.130)
- [wasm-bindgen-macro-support 0.2.130](https://crates.io/crates/wasm-bindgen-macro-support/0.2.130)
- [wasm-bindgen-shared 0.2.130](https://crates.io/crates/wasm-bindgen-shared/0.2.130)
- [web-time 1.1.0](https://crates.io/crates/web-time/1.1.0)
- [windows-link 0.2.1](https://crates.io/crates/windows-link/0.2.1)
- [windows-sys 0.52.0](https://crates.io/crates/windows-sys/0.52.0)
- [windows-sys 0.61.2](https://crates.io/crates/windows-sys/0.61.2)
- [windows-targets 0.52.6](https://crates.io/crates/windows-targets/0.52.6)
- [windows_aarch64_gnullvm 0.52.6](https://crates.io/crates/windows_aarch64_gnullvm/0.52.6)
- [windows_aarch64_msvc 0.52.6](https://crates.io/crates/windows_aarch64_msvc/0.52.6)
- [windows_i686_gnu 0.52.6](https://crates.io/crates/windows_i686_gnu/0.52.6)
- [windows_i686_gnullvm 0.52.6](https://crates.io/crates/windows_i686_gnullvm/0.52.6)
- [windows_i686_msvc 0.52.6](https://crates.io/crates/windows_i686_msvc/0.52.6)
- [windows_x86_64_gnu 0.52.6](https://crates.io/crates/windows_x86_64_gnu/0.52.6)
- [windows_x86_64_gnullvm 0.52.6](https://crates.io/crates/windows_x86_64_gnullvm/0.52.6)
- [windows_x86_64_msvc 0.52.6](https://crates.io/crates/windows_x86_64_msvc/0.52.6)
- [x509-parser 0.18.1](https://crates.io/crates/x509-parser/0.18.1)
- [yasna 0.5.2](https://crates.io/crates/yasna/0.5.2)

## `MIT OR Apache-2.0 OR LGPL-2.1-or-later`

- [r-efi 7.2.0](https://crates.io/crates/r-efi/7.2.0)

## `MIT OR Apache-2.0 OR Zlib`

- [lru-slab 0.1.3](https://crates.io/crates/lru-slab/0.1.3)

## `MIT/Apache-2.0`

- [asn1-rs-impl 0.2.0](https://crates.io/crates/asn1-rs-impl/0.2.0)
- [minimal-lexical 0.2.1](https://crates.io/crates/minimal-lexical/0.2.1)
- [rusticata-macros 4.1.0](https://crates.io/crates/rusticata-macros/4.1.0)
- [version_check 0.9.5](https://crates.io/crates/version_check/0.9.5)

## `Unlicense OR MIT`

- [memchr 2.8.4](https://crates.io/crates/memchr/2.8.4)

## `Zlib OR Apache-2.0 OR MIT`

- [tinyvec 1.13.3](https://crates.io/crates/tinyvec/1.13.3)
