# Benchmarks, Testing & Reproducibility

The times of Roman alerts and of SFFT on the A40 and the CPU are of `main` on 2027-01-02, and those of SFFT on the A100 of 2026-12-30.

---

## 1. Roman WFI Full Alert Pipeline (`skydiff-alerts`)

Measured on real exposures of 18 detectors with their references (up to 16 each), from reading the ASDF files to writing the packs. The images were on a local disk and in memory; read from the disk for the first time, an exposure takes up to 2.5 times as long. All 18 detectors run at the same time, each in a process of its own (`RAYON_NUM_THREADS=8`):

| Field | One detector alone, EPYC 7763 (8T) | 18 detectors, 64 cores of EPYC 7763 | 18 detectors, 128 cores of EPYC 9534 |
|---|---:|---:|---:|
| **Sparse**, 1062 F062 (6–12 references) | 11.8 s | 24 s | 13 s |
| **Sparse**, 1400 F146 (12–15 references) | 19.1 s | 38 s | 18 s |
| **Sparse**, 1089 F158 (16 references) | 26.6 s | 63 s | 31 s |
| **Galactic Bulge**, 1054 F213 | 35 s | 92 s | 47 s |
| **Large Magellanic Cloud**, 1018 F146 | 75 s | 176 s | 76 s |

A detector takes 2.3–4.3 GB of memory. The median time between exposures is 340–357 s in programs 1062 and 1400, 159 s in 1089, 101 s in 1054 and 117 s in 1018, so a server with 128 cores keeps up in all of these fields, and one with 64 cores in all but the last.

---

## 2. Core SFFT & ZOGY Image Subtraction (`skydiff`)

Compute time per detector for Lanczos-3 astrometric alignment, cross-convolution, SFFT kernel fit, change-rejected refit (`Changes`), and noise decorrelation (FITS disk I/O + decompression typically adds `0.1–0.3 s` per detector):

| Survey (Detector Size × Count) | NVIDIA A100 (4 workers) | NVIDIA A40 (4 workers) | EPYC 7763 CPU (16T / 1T) | Full Exposure, 64 cores of EPYC 7763 |
|---|---:|---:|---:|---:|
| **DECam** (`4094 × 2046` × 61 CCDs, `hw=1 deg=2`) | **0.047 s** | **0.119 s** (`0.152 s` 1-stream) | **1.20 s** / **2.42 s** | 4.9 s |
| **ZTF** (`3072 × 3072` × 64 quads, `hw=2 deg=2`) | **0.060 s** | **0.203 s** (`0.261 s` 1-stream) | **0.59 s** / **2.60 s** | 4.4 s |
| **Roman SFFT only** (`4088²` × 18 SCAs, `hw=2 deg=0`) | **0.087 s** | **0.233 s** (`0.284 s` 1-stream) | **1.36 s** / **4.44 s** | |
| **JWST NIRCam** (`2048²` × 10 dets, `hw=2 deg=0`) | | **0.055 s** (`0.080 s` 1-stream) | **0.28 s** / **1.08 s** | |
| **ATLAS** (`1024²` cutout, `hw=2 deg=0`) | | **0.014 s** (`0.025 s` 1-stream) | **0.067 s** / **0.22 s** | |

- **Apple M1 Max (10T CPU)** reference points: DECam `0.317 s` (SFFT) / `0.221–0.398 s` (ZOGY), ZTF `0.435 s` (SFFT).
- **GPU ZOGY** (`cuda/zogy.cu`, given calibration, aligned): DECam `4094 × 2046` takes **`0.077 s`** on NVIDIA H100 (`2.37×` vs 8T EPYC 9534 `0.184 s`) and **`0.163 s`** on NVIDIA A40 (`2.40×` vs 8T EPYC 7763 `0.391 s`); Roman `4088 × 4088` takes **`0.161 s`** on H100 (`1.75×` vs 8T) and **`0.274 s`** on A40 (`1.36×` vs 8T), with `max_diff ≤ 1.2e-7`.
- **GPU Undersampled `Scene::new`** (`cuda/scene.cu`, 16-ref Roman `4088 × 4088`, 4,096 tiles): **`7.0 – 7.9 s`** on NVIDIA A40 vs `9.8 s` on 8-core EPYC 7763 (including `1.8 s` CPU `clean()`), bit-exact repeatable across runs (`0.0` diff); set `SKYDIFF_DEVICE=cpu` to force CPU execution.
- **CPU ZOGY** on DECam `4094 × 2046` (1 EPYC core): `1.45 s` (given calibration) / `2.35 s` (fitted calibration).
- **Source & transient helpers**: `find_sources` takes `~0.04–0.14 s` (10–16T) and `find_transients` takes `~0.04 s`.

---

## 3. Running Tests & Verification

### Rust Workspace Tests
```bash
# Run all unit and integration tests across skydiff, forced-phot, and skydiff-alerts
cargo test --workspace --release

# Lint and formatting (matches CI)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```
The core `skydiff` suite validates every step against reference SFFT Python outputs and `astropy` WCS fixtures stored in `tests/data/`, plus end-to-end synthetic transient flux/noise recovery.

### CUDA Verification (on a machine with an NVIDIA GPU)
```bash
make -C cuda
SFFT_CUDA_LIBRARY=$PWD/cuda/libsfft_cuda.so cargo test --workspace --features cuda --release
```
Compares GPU SFFT, ZOGY, and undersampled `Scene::new` outputs against CPU and checks multi-stream and run-to-run repeatability.

### Python Tests
```bash
cd python
pip install -e . pytest   # or build wheel with maturin
pytest
```

---

## 4. Determinism & Reproducibility

`skydiff`, `forced-phot`, and `skydiff-alerts` are designed and tested to produce **bit-identical outputs across thread counts**:

- Parallel reductions in `Psf::from_stars` / `Psf::without_neighbours` (`phot/src/psf.rs`), `Scene::new` (`alerts/src/scene.rs`), SFFT normal-equation assembly (`src/solver.rs`), and GPU kernels (`cuda/sfft.cu`, `cuda/zogy.cu`, `cuda/scene.cu`) use fixed chunking and deterministic merge order independent of `RAYON_NUM_THREADS`. The GPU's SFFT adds with floating-point atomics only when its buffers would need more than 32 MB; ZOGY and `Scene::new` use none.
- CPU and GPU round differently: of 137,711 detections in 15 Roman images with added sources, 42 were found by only one of the two.
- Unit tests (`from_stars_is_independent_of_thread_count`, `scene_is_identical_across_thread_counts`) explicitly assert byte-for-byte equality across varying Rayon pool sizes.
- Control thread count explicitly via `RAYON_NUM_THREADS=N` when running multiple workers per host.
