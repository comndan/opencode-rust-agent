# Third-party components — provenance, licenses, checksums

Phase 3a runs the real OpenCode binary inside a proot-style Linux userspace.
Everything it uses is either bundled into the APK by CI (proot toolchain) or
downloaded on first use from its official source and SHA-256-verified before
unpacking (Ubuntu Base, OpenCode). Versions and hashes below are the pins the
code and CI enforce; changing any of them means changing both places.

## Bundled in the APK (staged by CI into jniLibs/arm64-v8a)

Downloaded by `.github/workflows/android.yml` from the official Termux apt
repository (`https://packages-cf.termux.dev/apt/termux-main/pool/main`), each
verified against the SHA-256 in Termux's own package index on 2026-12-21,
then renamed to `lib*.so` with the `libtalloc.so.2` dependency rewritten by
patchelf (binary contents otherwise unmodified):

| File in APK | Termux package | SHA-256 of .deb | License |
|---|---|---|---|
| `libproot.so` | `p/proot/proot_5.1.107.105_aarch64.deb` | `da329490a50b9708d3be17357013cb3cd1c20b84c1849b51d437cb19ea2b1439` | GPL-2.0-or-later (upstream proot) |
| `libproot-loader.so` | (same proot package, `usr/libexec/proot/loader`) | (same) | GPL-2.0-or-later |
| `libtalloc.so` | `libt/libtalloc/libtalloc_2.6.0_aarch64.deb` | `9e1a28ccd53d96cf3f45ee51275f006f642cada4ee551dc38a1a96d4978d753d` | LGPL-3.0-or-later (Samba talloc) |
| `libandroid-shmem.so` | `liba/libandroid-shmem/libandroid-shmem_0.7_aarch64.deb` | `0da3a24d558b93c92bcf8d611e0826a99ff96e396b148e6cdf33b47c47c57ff6` | MIT (Termux) |

Note: the older pins used by the earlier Kotlin Lite build
(proot 5.1.107.102, libtalloc 2.5.0) are no longer served by the Termux
mirror (HTTP 404, checked 2026-12-21), so the current index versions above
are pinned instead.

## Downloaded on first use (phone, SHA-256 verified in-app before use)

| Component | Official source | SHA-256 | License |
|---|---|---|---|
| Ubuntu Base 24.04.5 (noble), arm64 — `ubuntu-base-24.04.5-base-arm64.tar.gz` (~30 MB) | Canonical: `https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/` (hash matches Canonical's SHA256SUMS) | `a91d5a93010193712d346d761372b7c9db6dfcf093893161c64ca107f05914f2` | Ubuntu terms; the included packages keep their own (mostly free-software) licenses. Tarball used unmodified. |
| OpenCode CLI 2.4.3, linux-arm64 — `cli-linux-arm64-2.4.3.tgz` (~123 MB), member `package/bin/opencode` | npm registry: `https://registry.npmjs.org/@opencode/cli-linux-arm64/-/cli-linux-arm64-2.4.3.tgz` | `b6310e052c3403902f637f4a56890afe4e7d570fe131f153b198006d711741a3` | MIT (per registry metadata and the package's own `package.json`) |

Both downloads were re-verified against these hashes from a clean machine
on 2026-12-21. After a successful first setup the downloaded archives are
deleted; only the extracted rootfs and the OpenCode binary inside it remain
in app-private storage, removed by uninstalling the app.

## What is NOT redistributed here

No API keys, accounts, keystores or secrets are included anywhere. The
OpenCode binary is not bundled in the APK; it is fetched from the official
npm registry at first setup and executed only after its checksum matches.
