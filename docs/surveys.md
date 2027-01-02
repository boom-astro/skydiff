# Supported Surveys & Cameras

`skydiff` supports five instruments across its libraries and CLIs.

## Capability Matrix

| Survey / Camera | Detector Geometry | `skydiff` (SFFT / ZOGY) | `forced-phot` (Light Curves) | `skydiff-alerts` (Alert Stream) | Input Files |
|---|---|---|---|---|---|
| **Roman WFI** | 18 × `4088 × 4088` SCAs (`0.11″/px`) | Yes (CPU & GPU) | Yes (`1024²` cutout) | **Yes** (`--telescope roman`, incl. `stack`) | `*_cal.asdf` (L2 ASDF + gWCS) |
| **JWST NIRCam** | 10 detectors (`2048²` SW/LW) | Yes (CPU & GPU) | Yes (`2048²` cutout) | **Yes** (`--telescope jwst`, incl. `stack`) | `*_cal.fits` (MAST Level 2b FITS) |
| **ZTF** | 64 × `3072 × 3080` quadrants (`1.01″/px`) | Yes (CPU & GPU) | Yes (`1024²` cutout) | **Yes** (`--telescope ztf`, incl. `stack`; reads a folder) | `*_sciimg.fits`, `*_refimg.fits` + `*_mskimg.fits` |
| **DECam** | 60 × `4094 × 2046` CCDs (`0.26″/px`) | Yes (CPU & GPU) | Yes (`2048²` cutout) | **Yes** (`--telescope decam`, incl. `stack`; asks NOIRLab) | `*_ooi_*.fits.fz` + `*_ood_*.fits.fz` |
| **ATLAS** | `0.4°` PDS cutouts (`1.86″/px`) | Yes (CPU & GPU) | Yes (`1024²` cutout) | Subtraction core ready; no archive/model/schema adapter yet | PDS cutout FITS |

---

## Camera Details (`phot/src/`)

### Roman Wide Field Instrument (`phot/src/roman/`)
- **Files**: Level-2 calibrated ASDF (`*_cal.asdf`) with embedded binary/compressed pixel arrays (`asdf.rs`) and compiled gWCS transforms (`gwcs.rs`).
- **Noise & masking**: Uses the per-pixel error/variance and DQ arrays from the ASDF file. Diffraction spikes of bright stars are masked in sparse fields (`forced-phot`); in `skydiff-alerts`, spikes raise the error instead, and their features are passed to the scorer.
- **PSF**: Undersampled (`width ≈ 0.64 px`); fitted on an oversampled B-spline grid with crowded-field neighbor deblending (`Psf::without_neighbours`) when source density exceeds the crowded threshold.
- **Zero point**: Total flux (AB, nanojanskys, ZP = `31.4`), normalized using STPSF encircled-energy fractions within 10 pixels. Repeatability across 99 images and all 18 detectors is `0.025 mag`.
- **Alert pipeline**: Full support (`watch`, `search`, `plan`, `measure`, `batch`, `link`, `alerts`, `stack`), default Kafka topic `roman_alerts`.

### JWST NIRCam (`phot/src/jwst.rs`)
- **Files**: Level-2b single-detector calibrated FITS (`*_cal.fits`, in MJy/sr). MIRI is not supported.
- **Detectors**: Numbered `1–5` for `NRCA1–4`, `NRCALONG` and `6–10` for `NRCB1–4`, `NRCBLONG`.
- **Preprocessing**:
    - Masks `BAD` (`DQ & 1`) and marks `SUSPECT` (`DQ & 6`, jump/saturated ramp pixels).
    - Removes 1/f readout stripes along rows (`READ = 512` amplifier strips, rejecting pixels >2.5σ above sky or >5σ dark).
    - Masks 8-direction diffraction spikes (`30°` hex mirror + `0°/180°` strut) and halos.
- **PSF**: Uses bundled [STPSF](https://stpsf.readthedocs.io) templates (`phot/psf/jwst.gz`) per detector and filter, refined by up to 10% from available field stars (since high-latitude JWST fields often have fewer than 12 bright stars).
- **Zero point**: Total flux (all light, AB nJy) from STPSF normalization.
- **Alert pipeline**: Supported via `--telescope jwst` (default Kafka topic `jwst_alerts`). Uses an earlier model for Roman (`roman-4`), which finds more of the faint sources in its images than `roman-5`, pulls references across all programs, filters `FULL` subarray and `FIXED` targets (resolving pupil-wheel narrow/medium filters), and leaves Roman-specific `diaObject` band statistics and `plan`/`pass`/`segment` fields `null`. Where only two references cover a pixel and disagree, the science image breaks the tie (`dark_defects = true`) to handle dark bad pixels.

### ZTF (`phot/src/ztf.rs`)
- **Files**: Science (`*_sciimg.fits`) and reference (`*_refimg.fits`) quadrant images, paired with sibling mask files (`*_mskimg.fits`) for science exposures (references require no mask).
- **Sky & noise**: Cell-based sky (`128 px` cells) with scatter + gain noise; where faint stars scatter a crowded sky more than its electrons do, the electrons' noise is used.
- **PSF & subtraction**: Fitted from the `100` stars nearest the target (`cutout = 1024`, `half_width = 2`, `kernel_degree = 2`, Lanczos-3 interpolation).
- **Zero point**: Matched to IPAC's PSF-fit zero point (7-pixel aperture scale in the header).
- **Validation**: Dimmed real-star injection recovery over three nights (27 stars) gives measured/injected flux ratios of `1.005`, `1.002`, and `0.993`.
- **Alert pipeline**: Supported via `--telescope ztf` (default Kafka topic `ztf_alerts`), for images in a folder. Whole quadrants are matched to their `*_refimg.fits` with `subtract_pair` (`kernel_degree = 0`, flux scale of degree 1), and a model trained on ZTF's images (`ztf-3`) scores what is left.

### DECam (`phot/src/decam.rs`)
- **Files**: NOIRLab InstCal multi-extension FITS (`*_ooi_*.fits.fz`) with matching DQ mask (`*_ood_*.fits.fz`). `forced-phot` automatically locates and reads only the CCD extension containing the target coordinates.
- **PSF & subtraction**: Fitted from the `100` stars nearest the target (`cutout = 2048`, `half_width = 1`, `kernel_degree = 2`, Lanczos-3 interpolation).
- **Zero point**: Total flux. Legacy Surveys reductions (`_ls9`, `_ls10`) lack standard InstCal zero points and are rejected; use `_v1`, `_v2`, or `_vx`. Note that NOIRLab InstCal r-band zero points measured `0.059 mag` brighter than DES DR2 (scatter `0.013 mag` across detectors) in testing; cross-check against a catalog if absolute calibration better than ~0.06 mag is required. A file `NAME.zero` beside `NAME.fits.fz`, with a number, replaces the zero point of the header (`phot::zero_file`).
- **Alert pipeline**: Supported via `--telescope decam` (default Kafka topic `decam_alerts`), for the InstCal images of a proposal at NOIRLab. Every exposure gets its zero point from stars of Gaia, as quick reductions (`_dsl`) have none and those of others were up to 1 mag off in testing. Up to 8 references are added up on the pixels of the new image (`skydiff::Coadd`) and matched to it with `subtract_pair` (`kernel_degree = 0`, flux scale of degree 1). A model trained on DECam's images (`decam-1`) scores what is left.

### ATLAS (`phot/src/atlas.rs`)
- **Files**: `0.4°` PDS/CATCH cutouts around the target position.
- **PSF & subtraction**: Fitted from the `100` nearest stars (`cutout = 1024`, `half_width = 2`, `kernel_degree = 0`, Lanczos-3 interpolation).
- **Zero point**: Total flux, dividing `MAGZPT` by `EXPTIME` (ATLAS zero points are per second).
- **Caveats**: PDS cutouts carry no pixel mask, so cosmic rays directly on the target are not masked beforehand.
- **Validation**: Across 14 transients, fluxes average `1.01×` the ATLAS forced photometry server (`0.05` scatter), with 10% lower blank-sky scatter on 19 empty positions.

---

## Adding a New Camera to `phot`

To add another instrument to `forced-phot` (or use it from Rust), implement a loader module under `phot/src/` that returns a `phot::Image` with its `Camera` configuration:

```rust
pub struct Camera {
    pub width: Option<f64>,         // Fixed Gaussian sigma (px), or None if seeing varies
    pub crowded: Option<bool>,      // Force crowded-field PSF mode, or None to auto-detect
    pub nearest: Option<usize>,     // Fit PSF from N nearest stars (for spatially varying PSFs)
    pub sky_cell: usize,            // Sky background mesh cell size (px)
    pub cutout: usize,              // Cutout side length for forced photometry (px)
    pub half_width: usize,          // SFFT kernel half-width
    pub kernel_degree: usize,       // SFFT spatial polynomial degree (0 = constant)
    pub interpolation: Interpolation, // Lanczos3 (ground) or Bilinear (sharp/undersampled)
    pub sharp: bool,                // Undersampled PSF flag (enables template star removal)
    pub dark_defects: bool,         // Let science break 2-reference ties in Scene::clean
    pub at_edges: Option<[f64; 2]>, // How much more of stars is left near the edges, and over how many px
    pub spikes: Option<Spikes>,     // Diffraction-spike geometry, if any
    pub farthest: f64,              // How far from the position asked for a source may be (px)
}
```

Register `holds(&Fits)` and `open(Fits)` in `phot/src/image.rs` (`Image::open`) and `Exposure`, `Psf`, and `light_curve` work automatically.
