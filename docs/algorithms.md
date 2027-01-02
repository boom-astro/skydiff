# Algorithms & Architecture

`skydiff` implements three distinct image-subtraction and transient-detection workflows, chosen to match the PSF sampling and observing regime of each telescope.

## Overview: Choosing a Method

| Pipeline | Best for | PSF matching | Space-varying PSF | Noise model | Compute |
|---|---|---|---|---|---|
| **SFFT** (`skydiff::subtract_pair`, `skydiff.subtract`) | Ground-based well-sampled images (ZTF, DECam, ATLAS) or PSF-uncertain pairs | Spatially varying delta-basis kernel fitted by linear least squares | Implicit via kernel variation | Decorrelated in Fourier space (`f32`/`f64`) | CPU or NVIDIA GPU (`cuda`) |
| **ZOGY** (`skydiff::subtract_zogy`, `skydiff.subtract_zogy`) | Sparse fields or images with well-known PSFs | Direct cross-convolution using given PSFs (no kernel fit) | Explicit grid of PSFs per tile (`part = 512`) | Exact variance + source + astrometric error | CPU or NVIDIA GPU (`cuda`) |
| **Undersampled Scene** (`skydiff-alerts`) | Space telescopes whose pixels undersample the PSF (Roman WFI, JWST NIRCam) | 2× fine-grid B-spline sky model + joint star deblending + PSF residual polish | Continuous polynomial PSF polish across detector | Pixel-independent science noise (science image untouched) | CPU or NVIDIA GPU (`cuda`) |

---

## 1. SFFT Image Subtraction (`src/`)

Based on Hu et al. (2022, ApJ, 936, 157), `skydiff` solves for a spatially varying convolution kernel $K(y,x)$, flux scale $S(y,x)$, and optional background difference $B(y,x)$ such that:

$$R * K + B \approx I$$

where $R$ is the aligned reference image and $I$ is the science image.

### End-to-End Flow (`subtract_pair`)
1. **Astrometric alignment (`mapping.rs`, `wcs.rs`, `resample.rs`)**:
    - Reads TAN, TAN-SIP, and TPV FITS WCS headers (or accepts any custom `Mapping` callback, such as Roman's compiled gWCS in `phot/src/roman/gwcs.rs`).
    - Resamples the reference image, its variance, and its PSF onto the science pixel grid using bilinear or Lanczos-3 interpolation.
    - For references with much finer pixels than the science image (e.g. Legacy Surveys DECam bricks matched to a 1″ survey), `Mosaic` averages tiles onto coarse science pixels with Gaussian smoothing to avoid losing flux between pixel centers.
2. **Source selection (`selection.rs`)**:
    - `find_sources` smooths the background-subtracted image with its PSF, selects pixels above `threshold * sky_sigma`, and excludes saturated stars (plus wings), sources with missing peak pixels, and caller-supplied exclusion coordinates.
    - Only pixels where both science and reference contain valid sources enter the fit; masked and `NaN` pixels are weighted to zero rather than zero-filled.
3. **Cross-convolution (`pair.rs`, `fft.rs`)**:
    - Science is convolved with the reference PSF, and reference with the science PSF, so both images share an approximately matched PSF before kernel fitting. A small kernel (`half_width = 1` or `2`) then absorbs residual PSF differences and sub-pixel shifts.
4. **Linear least-squares kernel fit (`solver.rs`, `basis.rs`, `cuda/sfft.cu`)**:
    - Represents the kernel on a $(2h+1)\times(2h+1)$ delta-function basis whose coefficients vary spatially as polynomials or B-splines (`Basis::Polynomial`, `Basis::Spline`).
    - Evaluates the normal-equation matrix $A$ and right-hand side $b$ via FFT cross-correlations (on CPU via `realfft`/`rustfft`, or on NVIDIA GPUs via cuFFT + custom fused kernels in `cuda/sfft.cu`), then solves the symmetric system.
    - Supports optional roughness regularization (`regularization`) and constant, kernel-coupled, or independently varying flux scaling (`Scaling`).
5. **Change rejection & refit (`Changes`)**:
    - By default, pixels where $|I - (R * K + B)|$ exceeds both `sigma` times local noise (default `5.0`) and `share` of the local source flux (default `0.05`) are masked out and the fit is repeated once. This prevents bright transients (e.g. supernovae on galaxies) from biasing the kernel and losing flux.
6. **Noise decorrelation (`decorrelate.rs`)**:
    - Cross-convolution correlates pixel noise. `skydiff` applies the ZOGY-style Fourier decorrelation filter to the difference image, producing pixel-independent noise, a matching per-pixel variance map, a filtered science image (for residual checks), and the effective difference PSF (`d.psf(science.psf)`).
7. **Quality checks & transient extraction (`transients.rs`, `stack.rs`, `check.rs`)**:
    - `psf_flux` computes matched-filter point-source flux and error at every pixel.
    - `Stack` combines multiple differences sharing a reference, weighting by inverse variance, clipping outliers (cosmic rays / moving objects) when ≥3 layers exist, and accounting for correlated reference noise (`reference_share`).
    - `find_transients` extracts peaks/holes above threshold and computes PSF `misfit` (`is_like_a_star()` requires `misfit < 0.3`).
    - `check_transients` inspects the pre-subtraction science and reference images to flag cosmic rays and negative holes.
    - `residual` / `residuals` measure the fraction of bright-source flux remaining in the difference (good ground-based subtractions are `< 0.1`; values `> 0.2` in any sub-grid cell indicate local alignment or PSF failure).

---

## 2. ZOGY Subtraction (`src/zogy.rs`)

Implements Zackay, Ofek & Gal-Yam (2016, ApJ, 830, 27) without fitting a convolution kernel:

- **Calibration**: Estimates flux scale, background offset, and sub-pixel shift from matched sources unless a `Calibration` is provided explicitly.
- **Tiled Fourier filtering**: Processes the image in overlapping tiles (`part = 512` pixels by default), allowing both pixel variances and PSFs (`psfs` grid of stamps) to vary across the frame. Runs on CPU via `realfft`/`rustfft` or on NVIDIA GPUs via batched cuFFT (`cuda/zogy.cu`, `Gpu::subtract_zogy`, and `skydiff.subtract_zogy(..., device=...)`).
- **Outputs**: Produces the decorrelated proper difference image `image`, `variance`, matched-filter `flux` and `error`, astrometric-error-corrected detection statistic `corrected_score` (incorporating `position_error`), and fractional PSF pixel coverage `covered`.
- **When to prefer ZOGY vs SFFT**: ZOGY excels in sparse fields with too few sources to constrain a polynomial kernel, or when PSFs are accurately known. If the supplied PSF width is off by ~5%, ZOGY leaves ~5% bright-source residuals whereas SFFT adapts via its fitted kernel and remains near ~1%.

---

## 3. Undersampled Space Alert Pipeline (`alerts/src/`)

Space telescopes such as Roman WFI and JWST NIRCam have PSFs narrower than or comparable to one pixel. Resampling an image onto another pixel grid introduces large interpolation errors around sharp sources. `skydiff-alerts` avoids resampling the new science image altogether. The pixels of ZTF and DECam do sample their PSFs, so their images take another way through steps 2 and 3 (`alerts/src/ground.rs`): `subtract_pair` matches ZTF's one `*_refimg.fits`, or the sum of DECam's earlier images on the pixels of the new one (`Coadd`, `src/coadd.rs`), to the whole quadrant or detector. The later steps are the same:

```
  Earlier references (up to 16)                New science image (untouched)
  ┌───────────────────────────┐                ┌───────────────────────────┐
  │ 1. Exposure::whole        │                │ 1. Exposure::whole        │
  │    (sky, mask, PSF, stars)│                │    (sky, mask, PSF, stars)│
  └─────────────┬─────────────┘                └─────────────┬─────────────┘
                │                                            │
                ▼                                            │
  ┌───────────────────────────┐                              │
  │ 2. Astrometric tie &      │◄─────────────────────────────┤
  │    flux scaling (subtract)│                              │
  └─────────────┬─────────────┘                              │
                │                                            │
                ▼                                            │
  ┌───────────────────────────┐                              │
  │ 3. Fine-grid Scene::new   │                              │
  │    2× B-spline CG solver  │                              │
  │    (64×64 pixel tiles)    │                              │
  └─────────────┬─────────────┘                              │
                │                                            │
                ▼                                            │
  ┌───────────────────────────┐                              │
  │ 4. Joint point-source     │                              │
  │    deblending (points.rs) │                              │
  │    & PSF blend (blend.rs) │                              │
  └─────────────┬─────────────┘                              │
                │                                            │
                ▼                                            ▼
  ┌────────────────────────────────────────────────────────────────────────┐
  │ 5. Predict reference on science pixels + spatial PSF polish (polish.rs)│
  │    → Difference image, empirical source-error model, matched-filter map│
  └──────────────────────────────────┬─────────────────────────────────────┘
                                     ▼
  ┌────────────────────────────────────────────────────────────────────────┐
  │ 6. Candidate extraction (≥5σ) + 34 features + 400-tree GBDT + CNN      │
  └──────────────────────────────────┬─────────────────────────────────────┘
                                     ▼
  ┌────────────────────────────────────────────────────────────────────────┐
  │ 7. Pack (.pack) → SQLite Store linking, multi-exposure confirmation,   │
  │    reference-flux recovery → RAPID Avro packets / Kafka / Stacks       │
  └────────────────────────────────────────────────────────────────────────┘
```

### Key Stages

1. **PSF Estimation & Crowded Deblending (`phot/src/psf.rs`)**:
    - Models the PSF on an oversampled bicubic B-spline grid solved by IC(0)-preconditioned conjugate gradients.
    - In crowded fields (e.g. Galactic Bulge, LMC), `Psf::without_neighbours` iteratively fits each calibration star simultaneously with all neighboring sources in its stamp (using 2D overlap normal equations and in-place Cholesky factorization), subtracts the neighbors, and refits the PSF across deterministic parallel chunks.
2. **Oversampled Reference Scene (`alerts/src/scene.rs`)**:
    - First runs `clean()` (per-pixel stack median across resampled references + separable 3×3 min/max envelope) to mask single-image cosmic rays and defects.
    - Solves for the sky brightness on a `FINE = 2` (2× oversampled) bicubic B-spline grid in independent `64 × 64` pixel tiles (`6`-pixel margin) using preconditioned conjugate gradients (`Squares` normal equations regularized by a 15-tap separable PSF autocorrelation `Likeness`), rejects >5σ outlier samples, and refits.
3. **Joint Star Modeling, PSF Matching & Polish (`points.rs`, `blend.rs`, `polish.rs`, `subtract.rs`)**:
    - Stars are too sharp for even a 2× grid. `points.rs` fits point sources jointly across all references, removes them from the scene, and re-renders them directly onto the science pixel grid using the science image's own PSF.
    - `blend.rs` convolves the diffuse fine-grid scene to match the science PSF.
    - `polish.rs` measures any spatially varying PSF residual on bright stars across the detector and adds that correction to all predicted sources.
    - Because the science image is never resampled, its pixel noise stays uncorrelated and new transients retain the exact native PSF.
4. **Candidate Extraction & Scoring (`find.rs`, `look.rs`, `score.rs`, `network.rs`)**:
    - Finds positive and negative changes ≥5σ, measures DAOFIND sharpness/roundness, windowed second moments, 3-pixel aperture flux, nearest reference stars/galaxies (`neighbors.rs`), and pixel history in adjacent exposures of the same detector (`beside.rs`, catching hot pixels and persistence).
    - Evaluates **34 tabular features** (`FEATURES` in `alerts/src/find.rs`) through the bundled `roman-5` model:
        - **400 gradient-boosted decision trees** (`alerts/model/roman.json`).
        - **7-layer 3×3 CNN + feature MLP** (`alerts/model/roman.net`) run on candidates that pass the tree pre-filter: takes `3 × 63 × 63` cutouts (science, reference, difference scaled by $\operatorname{asinh}(v / \sigma) / 2.5$) through conv channels `3→32→32→64→64→128→128→192` (with 2×2 max pools after layers 1, 3, 5), joins a 2-layer feature MLP (`35→256→128`), and outputs log-odds weighted at `share = 0.4`.
        - Candidates with combined probability ≥ `0.3` trigger alerts.
5. **Object Linking, Confirmation & Reference-Flux Recovery (`store.rs`)**:
    - Links detections within `0.135″` (or `0.2″` for low-score detections) using declination zones in SQLite.
    - Combines exposures from the same night (`SOON = 0.5` days) to boost confirmed sources, suppress single-exposure flaws, and identify slow-moving solar system candidates (up to `10″/hr` via linear track linking).
    - **Reference-flux recovery**: Later exposures may include the transient in their own references, cancelling part or all of its difference flux. Each `.pack` stores per-pixel reference hole masks and weights so `Store` computes how much each reference contributed at the object's position and adds back the object's previously measured flux (`psfFlux` = total flux relative to pre-discovery baseline; `refFlux` = flux in the references without the object's part).
6. **Difference-Image Stacking (`coadd.rs`)**:
    - Combines `.pack` flux/error maps (no re-subtraction) over configurable time windows (e.g. 7 or 30 days) on `0.1°` sky cells per filter.
    - Clips outliers across epochs, scales blank-sky errors empirically while preserving systematic source-subtraction floors, checks detector-coordinate persistence (`nPlaces`, `restSnr`) and reference-self-difference residuals (`refDiffFlux`), and stores per-pixel inverse-variance-weighted mean dates (quantized to 64 `u8` steps per pixel) so every stacked detection and forced-photometry point carries the true mean MJD of the images covering that pixel.
