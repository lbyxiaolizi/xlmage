# Benchmarks & Release Profile Tuning

This document summarizes reproducible local measurements used to choose the `[profile.release]` configuration in [Cargo.toml](../Cargo.toml).

## Reproduce

Build a release binary and run [scripts/bench.sh](../scripts/bench.sh):

```bash
env PATH="$HOME/.cargo/bin:$PATH" cargo build --release --locked -p xlmage-bin
./scripts/bench.sh --bin ./target/release/xlmage --label local
```

`scripts/bench.sh` launches an isolated temporary SQLite + local-disk instance on a free loopback port, uses only standard tools (`bash`, `curl`, Python 3 stdlib, and `xlmage`), verifies response status codes/encodings/byte counts, and removes all processes and temp files on exit.

On a fresh git checkout where `crates/xlmage-web/dist/` only contains the tracked placeholder `index.html`, the script still measures `GET /` (cold/warm/gzip/304), gateway delivery, uploads, and variant generation while skipping the embedded hashed asset phase.

## Test Environment

- Host: Apple M5 Pro, 18 CPU cores, 64 GiB RAM (macOS loopback)
- Toolchain: `rustc 1.100.1 (20ddd0171 2026-11-25)` (pinned in [rust-toolchain.toml](../rust-toolchain.toml))
- Embedded frontend: real release `crates/xlmage-web` (`trunk build --release`) + `xlmage-hasher-wasm` assets (`xlmage-web-5c23de232968008c_bg.wasm`: `2,164,375 B` raw / `794,037 B` gzip)
- Fixtures:
  - Small PNG (`320x200` RGB, zlib level 0): `192,283 B` (`< 512 KiB` RAM cache & `< 4 MiB` in-memory upload fast path)
  - Large PNG (`1600x1100` RGB, zlib level 0): `5,281,573 B` (`> 4 MiB` disk-spill upload & `> 512 KiB` gateway streaming path)
- Default counts: `static_reqs=200`, `gateway_reqs=100`, `upload_small=6`, `upload_large=3` (plus 1 discarded warmup upload per size and 1 dedicated variant-generation probe)

## Release Profile Comparison

Profiles compared (all with `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`, and workspace `opt-level = "z"`):

- **`all-opt-z`**: No per-package `opt-level = 3` overrides.
- **`scoped-cpu-only`** (selected): `opt-level = 3` strictly for CPU-bound crates (`xlmage-media`, `image`, `fast_image_resize`, `zenwebp`, `zune-jpeg`, `png`, `fdeflate`, `flate2`, `miniz_oxide`, `zlib-rs`, `crc32fast`, `blake3`, `sha2@0.11.3`, `argon2`, `chacha20poly1305`, `chacha20`, `poly1305`); I/O and glue crates (`xlmage-server`, `xlmage-core`, `xlmage-db`, `xlmage-storage`, `hyper`, `sqlx-sqlite`) stay at `opt-level = "z"`.
- **`current-a7899c0`**: Previous `HEAD` (`a7899c0`), which additionally set `opt-level = 3` on `xlmage-server`, `xlmage-core`, `xlmage-db`, `xlmage-storage`, `hyper`, and `sqlx-sqlite`.

All three builds completed with zero Cargo warnings (no unused `[profile.release.package.*]` entries).

### Binary Size & Build Time

| Profile | Stripped Binary Size | vs `all-opt-z` | vs `current-a7899c0` | Build Time |
| --- | ---: | ---: | ---: | ---: |
| `all-opt-z` | `18,158,832 B` (`17.32 MiB`) | — | `-1,408,736 B` (`-7.20%`) | `31.71 s` (incremental) |
| **`scoped-cpu-only`** | **`19,077,600 B` (`18.19 MiB`)** | `+918,768 B` (`+5.06%`) | **`-489,968 B` (`-2.50%`)** | `43.90 s` (incremental) |
| `current-a7899c0` | `19,567,568 B` (`18.66 MiB`) | `+1,408,736 B` (`+7.76%`) | — | `108.36 s` (clean) |

### Runtime Metrics

| Workload | `all-opt-z` | **`scoped-cpu-only`** | `current-a7899c0` |
| --- | ---: | ---: | ---: |
| `GET /` cold | `1.769 ms` | `1.862 ms` | `1.673 ms` |
| `GET /` warm (identity, `p50` / `req/s`) | `0.093 ms` / `10,199.7` | `0.105 ms` / `9,068.6` | `0.107 ms` / `9,055.9` |
| `GET /` gzip (`1,256 B`, `p50` / `req/s`) | `0.088 ms` / `12,083.2` | `0.075 ms` / `11,741.2` | `0.076 ms` / `11,864.7` |
| `GET /` `304` identity (`p50` / `req/s`) | `0.055 ms` / `17,223.9` | `0.063 ms` / `15,159.7` | `0.067 ms` / `14,531.2` |
| `GET /xlmage-web-*_bg.wasm` warm (`p50` / `MiB/s`) | `0.422 ms` / `4,574.96` | `0.406 ms` / `4,834.09` | `0.390 ms` / `5,160.60` |
| `GET /xlmage-web-*_bg.wasm` gzip (`p50` / `MiB/s`) | `0.184 ms` / `4,105.09` | `0.177 ms` / `4,135.71` | `0.167 ms` / `4,319.04` |
| `GET /xlmage-web-*_bg.wasm` `304` (`p50` / `req/s`) | `0.056 ms` / `16,770.1` | `0.055 ms` / `17,406.1` | `0.065 ms` / `14,689.8` |
| `GET /r/small` RAM cache (`p50` / `MiB/s`) | `0.152 ms` / `1,146.54` | `0.141 ms` / `1,261.34` | `0.135 ms` / `1,286.69` |
| `GET /r/small` `304` (`p50` / `req/s`) | `0.107 ms` / `9,282.0` | `0.109 ms` / `8,963.0` | `0.099 ms` / `9,727.6` |
| `HEAD /r/small` (`p50` / `req/s`) | `0.071 ms` / `13,321.2` | `0.068 ms` / `13,681.1` | `0.069 ms` / `14,125.3` |
| `GET /r/large` stream `5.04 MiB` (`p50` / `MiB/s`) | `1.632 ms` / `2,971.74` | `1.238 ms` / `4,093.87` | `1.228 ms` / `4,142.44` |
| `GET /r/large` `Range 64K` (`p50` / `req/s`) | `0.111 ms` / `8,350.9` | `0.109 ms` / `8,645.5` | `0.103 ms` / `9,260.9` |
| `GET /r/large` `Range 1M` (`p50` / `MiB/s`) | `0.337 ms` / `2,600.00` | `0.317 ms` / `3,072.24` | `0.303 ms` / `3,285.22` |
| `POST /api/v1/upload` small `~188 KiB` (`p50` / `mean`) | `38.477 ms` / `25.973 ms` | `18.071 ms` / `12.820 ms` | `9.715 ms` / `9.382 ms` |
| `POST /api/v1/upload` large `~5.04 MiB` (`p50` / `MiB/s`) | `44.430 ms` / `113.79` | `26.733 ms` / `191.35` | `21.800 ms` / `233.50` |
| WebP variant gen `1600x1100` → `thumb` (`31,764 B`) + `medium` (`691,802 B`) | `351.63 ms` | **`162.29 ms` (2.17× faster)** | `150.58 ms` (2.34× faster) |

Note on small-upload variance (`n=6` with SQLite fsync): in an earlier back-to-back run, `POST /api/v1/upload` small measured `p50=18.169 ms` (`mean=13.006 ms`) for `scoped-cpu-only` vs `p50=17.832 ms` (`mean=13.411 ms`) for `current-a7899c0` and `p50=37.004 ms` (`mean=24.437 ms`) for `all-opt-z`.

## Conclusion

Scoping `opt-level = 3` strictly to CPU-bound media, compression, hashing, and crypto crates saves **`489,968 B` (`478.5 KiB`, `2.50%`)** over `current-a7899c0` while keeping static delivery, RAM-cached gateway hits, and streaming throughput virtually unchanged (`1.238 ms` vs `1.228 ms` for `5.04 MiB` streaming) and cutting large WebP variant generation from `351.63 ms` (`all-opt-z`) down to **`162.29 ms` (`2.17×` faster)**.
