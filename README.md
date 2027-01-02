# skydiff

Astronomical image subtraction in Rust (with Python bindings and optional NVIDIA CUDA acceleration), plus end-to-end forced photometry and real-time alert generation.

Its core subtraction methods are the Saccadic Fast Fourier Transform (SFFT) algorithm of [Hu et al. (2022)](https://doi.org/10.3847/1538-4357/ac7394), ported from [SFFT](https://github.com/thomasvrussell/sfft), and [ZOGY](https://doi.org/10.3847/0004-637X/830/1/27) (Zackay, Ofek & Gal-Yam 2016). For undersampled space telescopes, `skydiff-alerts` adds a 2× fine-grid B-spline reference solver, crowded-field PSF deblending, and a GBDT + CNN real/bogus classifier.

## Components & Survey Support

| Component | Purpose | Surveys | Docs |
|---|---|---|---|
| **[`skydiff`](src)** (root crate) | SFFT & ZOGY image subtraction, astrometric alignment, mosaicking, noise decorrelation, stacking, transient extraction | Any 2D FITS/WCS image | Below, [Algorithms](docs/algorithms.md) |
| **[`python`](python)** | Python (`skydiff`) bindings for SFFT, ZOGY, mosaicking, stacking, GPU execution, and resumable batch runs | Any NumPy/FITS image | [`python/README.md`](python/README.md), [Python API](docs/python-api.md) |
| **[`cuda`](cuda)** | Runtime-loaded NVIDIA CUDA library (`libsfft_cuda.so`) for GPU SFFT, ZOGY, and undersampled `Scene` | Any 2D image | [Benchmarks](docs/benchmarks.md) |
| **[`phot`](phot)** (`forced-phot` / `roman-phot`) | Cutout-based forced-photometry light curves over line-delimited JSON | Roman WFI, JWST NIRCam, ZTF, DECam, ATLAS | [`phot/README.md`](phot/README.md), [Protocol](docs/forced-phot-protocol.md), [Surveys](docs/surveys.md) |
| **[`alerts`](alerts)** (`skydiff-alerts`) | Full-frame MAST watcher, undersampled subtraction (SFFT for ZTF and DECam), SQLite object linking, difference stacking, RAPID/BOOM Avro + Kafka alerts | Roman WFI, JWST NIRCam, ZTF, DECam | [`alerts/README.md`](alerts/README.md), [Operations](docs/alerts-operations.md), [Alert Schema](docs/alert-schema.md) |

## Documentation

Full rendered documentation is published to **[boom-astro.github.io/skydiff](https://boom-astro.github.io/skydiff/)** (built automatically from `docs/` via GitHub Pages):

- **[Algorithms & Architecture](docs/algorithms.md)** — SFFT, ZOGY, and the undersampled fine-grid `Scene` + crowded PSF + ML scoring + stacking pipeline.
- **[Supported Surveys & Cameras](docs/surveys.md)** — Roman WFI, JWST NIRCam, ZTF, DECam, and ATLAS file formats, masks, zero points, PSF handling, and adding new cameras.
- **[`skydiff-alerts` Operations & CLI](docs/alerts-operations.md)** — Complete CLI reference, multi-node/HTCondor scaling (`alerts/osg/`), `store.sqlite` schema, and model training.
- **[Alert Schema & BOOM/Kafka Format](docs/alert-schema.md)** — RAPID v00.10 wire framing, schema `10` vs stack schema `1000010`, Roman vs JWST fields, and BOOM `--each` layout.
- **[`forced-phot` Protocol](docs/forced-phot-protocol.md)** — Stdin/stdout JSON commands, response fields, `Aim` modes (`known`, `nucleus`), `left_out` reasons, and Rust library usage.
- **[Python API Reference](docs/python-api.md)** — Complete reference for `skydiff` functions, result types, GPU device control, exceptions, and `skydiff.batch`.
- **[Benchmarks & Testing](docs/benchmarks.md)** — Current CPU/GPU timings across all surveys, test suites, CUDA verification, and thread-count determinism.

## Quickstart & Installation

Requires **Rust ≥ 1.88** (plus `g++`, `make`, and `perl` when building `skydiff-alerts` for bundled `rdkafka`/`sqlite`).

```bash
# Build the workspace (core library, forced-phot, and skydiff-alerts)
cargo build --release --workspace

# Optional: build the CUDA shared library (requires NVIDIA CUDA toolkit)
make -C cuda
export SFFT_CUDA_LIBRARY="$PWD/cuda/libsfft_cuda.so"

# Optional: install the Python package
pip install ./python
```

Pre-built containers with `forced-phot`, `roman-phot`, `skydiff-alerts`, and the Python package are published to GHCR (and synced to CVMFS for OSG):

```bash
# CPU container
docker run --rm ghcr.io/boom-astro/skydiff skydiff-alerts --help

# GPU container (also runs on CPU-only machines)
docker run --rm --gpus all ghcr.io/boom-astro/skydiff-gpu python -c "import skydiff; print(skydiff.get_device())"
```

## What works

- The fit and the subtraction on CPUs. Kernel, flux scale and background each vary as a polynomial or a B-spline; the flux scale can also be constant or follow the kernel.
- Per-pixel weights. Masked and missing pixels stay out of the fit, instead of entering it as zeros.
- A penalty on rough kernels, and the error of the flux scale for given noise.
- Alignment through the sky coordinates of the two images (TAN, TAN-SIP and TPV headers, or any function that maps positions), with bilinear or Lanczos interpolation of the images and the PSFs.
- References from other telescopes: tiles with finer pixels, such as DECam coadds of the Legacy Surveys, are joined and averaged onto the pixels of the science image.
- [ZOGY](https://doi.org/10.3847/0004-637X/830/1/27), the subtraction of Zackay, Ofek & Gal-Yam (2016), as a second method.
- Matching of the PSFs by convolving each image with the other's, and removal of the noise correlation that this leaves in the difference, with its variance and its PSF.
- The choice of the pixels to fit: the sources of each image, without saturated stars and without any others that you name.
- A repeated fit without what changed between the images, so that a supernova on a galaxy does not pull the fit and lose light to it.
- The flux of a point source and its error at every pixel.
- Stacks of differences, each weighted by its depth, without the cosmic rays and asteroids of single images. The error counts the noise of the reference, which all layers share.
- An error for the positions of the stars, so that what bright stars leave on their flanks is not taken for transients.
- The transients in a difference or a stack, each with a measure of how much of its light does not fit the PSF, which tells stars from cosmic rays, satellite trails and badly subtracted sources.
- A look at each transient in the two images before the subtraction, which finds those made by cosmic rays and by holes. The convolutions give both the shape of a star.
- A check of the difference, whole or part by part: the share of their light that bright sources leave in it.
- Reading of FITS images, also those compressed in tiles with Rice, PLIO or gzip.

SFFT takes the PSFs and the noise to be the same over the whole image; ZOGY can take them as they vary.

## Light curves from Roman, JWST, ZTF, DECam and ATLAS images

[`phot`](phot) holds `forced-phot`, a program that measures light curves of transients in the public images of the Roman and James Webb Space Telescopes, the Zwicky Transient Facility, the Dark Energy Camera and ATLAS. It does everything that takes around the subtraction: reading the files, sky coordinates, PSFs from the stars, and checks of the pointing and the zero points.

## Alerts from Roman's, JWST's, ZTF's and DECam's images

[`alerts`](alerts) holds `skydiff-alerts`, which watches the public archive of Roman, JWST or DECam, or a folder for images of ZTF, subtracts earlier images from each new one, tells real changes from false ones with a model trained on images of Roman, ZTF or DECam, and writes alerts.

## Use

```rust
use skydiff::{Basis, Model, Scaling, difference};

let model = Model {
    half_width: 4,
    kernel: Basis::Polynomial { degree: 2 },
    scaling: Scaling::Constant,
    background: Some(Basis::Polynomial { degree: 2 }),
    regularization: None,
};
// Images are [y, x] arrays on the same pixels, NaN where they have no value;
// `fit_pixels` is true around the sources to match.
let d = difference(&model, reference.view(), science.view(), fit_pixels.view())?;
println!("flux scale {}", d.solution.scale_at([512.0, 512.0]));
```

`subtract_pair` runs the whole chain on two images with their own pixels and PSFs:

```rust
use skydiff::{Changes, Exposure, Interpolation, Mapping, Selection, find_sources, psf_flux, subtract_pair};

let sources = find_sources(image.view(), sky_sigma, psf.view(), &Selection::default())?;
let science = Exposure { image: image.view(), variance: variance.view(), psf: psf.view(), sky_sigma, sources: sources.view() };
// The same for `reference`.
let to_reference = Mapping::between(&science_wcs, &reference_wcs, science.image.dim());
let changes = Changes::default();
let d = subtract_pair(&model, &science, &reference, Some(&to_reference), Interpolation::Lanczos3, Some(&changes))?;
let psf = d.psf(science.psf)?;
let (flux, error) = psf_flux(d.image.view(), d.variance.view(), psf.view())?;
```

`science` and `reference` are `Exposure`s: an image with its variance, its PSF and the pixels its sources cover. Leave saturated stars and their wings out of those pixels, because they bias the flux scale: `Selection` takes the level at which stars saturate, and positions to leave out. With `Changes`, the fit is repeated without sources whose light changed by more than 5% and five times the noise; `None` fits once. The images can be in single precision, which takes less memory. When only a part of the difference is needed, `match_pair` and then `decorrelate_part` take less time.

A reference with much finer pixels than the science image, whole or in tiles, first goes on the pixels of the science image, because interpolation would lose the light between them:

```rust
use skydiff::Mosaic;

let mut mosaic = Mosaic::new(science.image.dim(), 0.7);
for tile in &tiles {
    let to_tile = Mapping::between(&science_wcs, &tile.wcs, science.image.dim());
    mosaic.add(tile.image.view(), tile.variance.view(), &to_tile)?;
}
let (image, variance) = (mosaic.image, mosaic.variance);
```

A `Stack` adds up differences, and finds the transients in one or several:

```rust
use skydiff::{Layer, Stack, check_transients, residual, residuals};

let layer = Layer { image: d.image.view(), variance: d.variance.view(), psf: psf.view(), scale: 1.0, from_stack: None, shared: d.reference_share(psf.view())? };
let layers = [layer]; // the other nights
let stack = Stack::new(d.image.dim(), &layers, Some(4.0))?;
let transients = stack.find_transients(&layers, 5.0)?;
let doubts = check_transients(&transients, &science, &reference, Some(&map))?;
let stars = transients.iter().zip(&doubts).filter(|(t, doubts)| t.is_like_a_star() && !doubts.any());
let left = residual(d.image.view(), d.variance.view(), d.science.view(), science.sources)?;
let parts = residuals(d.image.view(), d.variance.view(), d.science.view(), science.sources, 4)?;
```

`left` is below 0.1 in good subtractions of images from the ground, and about 0.2 or more when they are three pixels apart. `parts` has the same for each of 4 by 4 parts of the image: when a quarter of a ZTF or DECam reference is moved by three pixels, `left` stays below 0.14, and the highest of `parts` is above 0.7.

Bright stars leave light on their flanks when the two images are not aligned to a few hundredths of a pixel. `is_like_a_star` drops most of it. `d.position_variance(psf.view(), 0.05)?`, added to the variance of the layer, counts it as noise instead, but that also hides transients on bright sources. In 12 pairs of WISE images, with 20 false peaks of each sign per image, the first finds about 90% of the fake transients put in galaxies at 9 to 11 times the noise, and the second 31%. Trails longer than about four pixels do not look like stars: for them, allow a `misfit` up to 0.5.

`check_transients` marks a peak as a hole when the image that the source is missing from is negative there, and as a cosmic ray when one hit the image with the source. In a difference of two DECam images they mark 45 of 63 negative peaks that look like stars, and in five of ZTF 94 of 108; of 2236 simulated transients, 8 were marked as holes, and only those on top of a cosmic ray as one.

The reference must not hold the transient's own light. For type Ia supernovae in ZTF, images from 30 days or more before the peak, or more than 400 days after it, are safe.

The two convolutions already match the PSFs, so a `half_width` of 1 or 2 is enough here. Where stars are only about two pixels wide, as in ZTF images, use 2 and Lanczos interpolation: bilinear interpolation blurs such stars by different amounts. With stars several pixels wide, as in most images from the ground, a larger kernel that varies over the image leaves the noise larger than its variance says. The difference is empty in a border as wide as the PSF.

`examples/subtract.rs` and `examples/pair.rs` do the same for images in `.npy` and `.npz` files.

### ZOGY

`subtract_zogy` does without a fitted kernel. It takes the PSFs of the two images as they are given, and makes the difference and the score that find the faintest transients. It suits images with few or no sources to fit a kernel to, or whose PSFs are known well. It does not suit images whose PSFs are uncertain: with accurate PSFs both methods leave about 1% of the light of bright sources in images of ZTF and DECam, but when the PSFs are 5% too wide ZOGY leaves about 5%, and SFFT hardly changes.

```rust
use skydiff::{Zogy, subtract_zogy};

// Fits the flux scale, the background and a small shift, unless `calibration` gives them.
let d = subtract_zogy(&Zogy::default(), &science, &reference, Some(&to_reference), Interpolation::Lanczos3)?;
println!("{:?}", d.calibration);
// The image in which to look for transients, in units of its noise with that of the sources.
let score = d.corrected_score.view();
// In science counts, as from `psf_flux` on the difference of `subtract_pair`.
let (flux, error) = d.flux_at([y, x]).ok_or("no value there")?;
// How much of a source's light would be on pixels with a value.
let covered = d.covered.view();
```

### On a GPU & Performance

`cuda::Gpu::subtract_pair`, `cuda::Gpu::subtract_zogy`, and `skydiff-alerts`'s undersampled `Scene::new` run on an NVIDIA GPU when the feature `cuda` is enabled and `libsfft_cuda.so` is available (set `SKYDIFF_DEVICE=cpu` to force CPU in `skydiff-alerts`). The CUDA code is in [`cuda`](cuda), a library that is looked for when the program runs, so that one build serves machines with and without a GPU. `make -C cuda` builds it with the CUDA toolkit; give its path in `SFFT_CUDA_LIBRARY`. To use it, a machine needs only the NVIDIA driver.

A DECam CCD (`4094 × 2046`, Lanczos-3 alignment + SFFT fit + change-rejected refit + decorrelation) takes **0.05 s** on an NVIDIA A100 (4 workers), **0.12 s** on an A40 (4 workers), **1.2 s** on 16 AMD EPYC 7763 cores, or **2.4 s** on one (4.9 s for the 61 CCDs of an exposure on 64 cores). Alerts for a Roman detector (`4088 × 4088`) take **12–27 s** (sparse), **35 s** (bulge), or **75 s** (LMC) on 8 EPYC 7763 threads. See [Benchmarks & Testing](docs/benchmarks.md) for all surveys.

### From Python

[`python`](python) holds the package `skydiff`, which runs on a GPU if there is one and on the CPU otherwise:

```python
difference = skydiff.subtract(science, reference, half_width=1, device="gpu")
difference = skydiff.subtract_zogy(science, reference)
```

### Containers

`ghcr.io/boom-astro/skydiff` holds `forced-phot`, `skydiff-alerts` and the Python package. `ghcr.io/boom-astro/skydiff-gpu` adds the CUDA library, and also runs on a machine without a GPU.

## Tests

`cargo test` compares every step with the answers of SFFT's own Python code, and the sky coordinates with astropy's, stored in `tests/data`. It also runs the whole chain on simulated images and checks a transient's flux and the noise against the truth.

`cargo test --features cuda` also compares the GPU's differences with the CPU's, on a machine that has one.

## Citation and license

Please cite Hu et al. 2022, ApJ, 936, 157, for SFFT, and Zackay, Ofek & Gal-Yam 2016, ApJ, 830, 27, for ZOGY. MIT license; SFFT is copyright its author under the same license.
