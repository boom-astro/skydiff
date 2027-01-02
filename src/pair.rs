use std::ops::Range;

use ndarray::parallel::prelude::*;
use ndarray::{Array2, ArrayView2, Axis, CowArray, Ix2, Zip, s};
use rayon::prelude::ParallelSlice;

use crate::align::{Interpolation, Mapping};
use crate::decorrelate::{
    Decorrelation, NoisePart, check_shape, compose, convolve_filled, psf_flux,
};
use crate::fourier::fast_size;
use crate::sources::{grow, psf_radius, smoothed, taper};
use crate::subtract::{Difference, difference_of_filled, fill_in_place, keep_missing};
use crate::system::{System, WeightedNormal};
use crate::{Basis, Error, Model, Pixel, Scaling, Solution};

/// The least part of a pixel that a reference source must cover for the fit to
/// use it.
pub(crate) const SOURCE_SHARE: f64 = 0.1;
/// The most times that a fit is repeated without what changed.
pub(crate) const REPEATS: usize = 5;
/// How many times the usual scatter of bright sources a change is at least. The
/// sources that changed can pull the first fit away from all the others.
pub(crate) const UNUSUAL: f64 = 3.0;

/// How many times its noise a pixel is at least for [`residual`].
const BRIGHT: f64 = 20.0;
/// The fewest such pixels that tell how a part of the image was subtracted.
const ENOUGH: usize = 200;

/// A fit is not repeated for a change of so few of its pixels.
pub(crate) fn settled(round: usize, pixels: usize) -> usize {
    if round == 0 { 0 } else { pixels / 1000 }
}

/// One image of a pair, on its own pixels.
#[derive(Debug, Clone, Copy)]
pub struct Exposure<'a, P = f64> {
    /// The image with its background subtracted, NaN where a pixel has no value.
    pub image: ArrayView2<'a, P>,
    pub variance: ArrayView2<'a, P>,
    /// An odd number of pixels a side, with the source at the centre.
    pub psf: ArrayView2<'a, f64>,
    /// The noise of a pixel of blank sky.
    pub sky_sigma: f64,
    /// True on sources; the fit uses the pixels where both images have one.
    /// Leave out saturated stars with their wings, which bias the flux scale.
    /// [`find_sources`](crate::find_sources) makes such a mask.
    pub sources: ArrayView2<'a, bool>,
}

/// What to take for a change between two images. The fit is repeated without the
/// pixels around it, so that a transient on a galaxy keeps all of its light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Changes {
    /// The least change, in units of the noise once the difference is smoothed to
    /// the width of a star.
    pub sigma: f64,
    /// The least change relative to the light there, above what imperfect PSFs
    /// leave on bright sources.
    pub share: f64,
}

impl Default for Changes {
    fn default() -> Self {
        Changes {
            sigma: 5.0,
            share: 0.05,
        }
    }
}

/// The difference of a pair, on the pixels and the flux scale of the science
/// image, with noise that is independent from pixel to pixel.
pub struct PairDifference<P = f64> {
    /// NaN where either image has no value, and in a border as wide as the PSF
    /// and half the kernel together. Pixels within a PSF of a missing one carry
    /// the error of the value assumed there; [`near`](crate::near) finds them.
    pub image: Array2<P>,
    pub variance: Array2<P>,
    /// The science image filtered as the difference is, so that its stars have
    /// the PSF of a transient in the difference.
    pub science: Array2<P>,
    pub solution: Solution,
    /// The number of pixels that entered the fit.
    pub fitted: usize,
    /// The number left out of it as they changed.
    pub changed: usize,
    pub(crate) reference_psf: Array2<f64>,
    pub(crate) decorrelation: Decorrelation,
}

impl<P> PairDifference<P> {
    /// How much of the variance of a flux measured in the difference comes from
    /// the noise of the reference. `psf` is that of a source in the difference.
    pub fn reference_share(&self, psf: ArrayView2<f64>) -> Result<f64, Error> {
        Ok(self.decorrelation.shares(psf)?[1])
    }

    /// The PSF in the difference of a source whose PSF in the science image is
    /// `psf`, on stamps of the same size. A stamp made for a source off the
    /// centre of its pixel gives the PSF there.
    pub fn psf(&self, psf: ArrayView2<f64>) -> Result<Array2<f64>, Error> {
        let both = compose(psf, self.reference_psf.view());
        self.decorrelation.kernel(both.view(), psf.nrows())
    }
}

impl<P: Pixel> PairDifference<P> {
    /// What to add to the variance of the difference so that the flux of a
    /// source, fitted with `psf`, has the error that stars leave when each image
    /// misses their positions by `pixels` along each axis.
    ///
    /// It is large on the flanks of bright stars of the reference, and close to
    /// zero elsewhere. The light of what changed does not count. Transients on
    /// bright sources are hidden too: [`Detection::is_like_a_star`] drops what
    /// stars leave and keeps those.
    ///
    /// [`Detection::is_like_a_star`]: crate::Detection::is_like_a_star
    pub fn position_variance(&self, psf: ArrayView2<f64>, pixels: f64) -> Result<Array2<P>, Error> {
        let reference = Zip::from(&self.science)
            .and(&self.image)
            .par_map_collect(|v, left| P::from_value(v.value() - left.value()));
        let (light, _) = psf_flux(reference.view(), self.variance.view(), psf)?;
        let scale = 2.0 * pixels * pixels * psf.iter().map(|v| v * v).sum::<f64>();
        let steps = [(-1, 0), (1, 0), (0, -1), (0, 1)];
        Ok(Zip::indexed(&light).par_map_collect(|(y, x), here| {
            let slopes = steps.iter().filter_map(|&(dy, dx)| {
                let beside = (y.checked_add_signed(dy)?, x.checked_add_signed(dx)?);
                let step = light.get(beside)?.value() - here.value();
                step.is_finite().then_some(step * step)
            });
            P::from_value(scale * slopes.sum::<f64>() / 2.0)
        }))
    }
}

/// Subtracts a reference from a science image.
///
/// The reference is brought to the science pixels (`to_reference` maps those to
/// the reference's; `None` when they are the same), each image is convolved with
/// the other's PSF, the reference is matched to the science image with `model`,
/// again without the `changes` if they are given, and the noise of the difference
/// is decorrelated. The PSFs, the kernel's effect
/// on the noise and the noise itself are taken to be those at the centre of the
/// image throughout. With stars several pixels wide that takes a small kernel, or
/// one that does not vary: a `half_width` of 1 is enough, because the PSFs are
/// matched already.
pub fn subtract_pair<P: Pixel>(
    model: &Model,
    science: &Exposure<P>,
    reference: &Exposure<P>,
    to_reference: Option<&Mapping>,
    interpolation: Interpolation,
    changes: Option<&Changes>,
) -> Result<PairDifference<P>, Error> {
    match_pair(
        model,
        science,
        reference,
        to_reference,
        interpolation,
        changes,
    )?
    .decorrelate()
}

/// The light that a pixel of a bright source keeps in the difference, as a share
/// of what it had: the median over the pixels of `sources`, those of the science
/// image, that stand out. `None` if there are none.
///
/// It tells whether a subtraction worked. In images from the ground it is below
/// 0.1, and about 0.2 or more when they are three pixels apart. [`residuals`]
/// tells it for each part of the image.
pub fn residual<P: Pixel>(
    image: ArrayView2<P>,
    variance: ArrayView2<P>,
    science: ArrayView2<P>,
    sources: ArrayView2<bool>,
) -> Result<Option<f64>, Error> {
    let mut shares = shares_left(image, variance, science, sources, 1)?;
    Ok(median(&mut shares[[0, 0]]))
}

/// The [`residual`] in each part of the image, cut into `parts` rows of as many
/// columns; NaN where bright sources have too few pixels to tell.
///
/// The highest is above 0.2 when the subtraction failed in one part, which the
/// median over the whole image does not show.
pub fn residuals<P: Pixel>(
    image: ArrayView2<P>,
    variance: ArrayView2<P>,
    science: ArrayView2<P>,
    sources: ArrayView2<bool>,
    parts: usize,
) -> Result<Array2<f64>, Error> {
    let mut shares = shares_left(image, variance, science, sources, parts)?;
    Ok(shares.map_mut(|shares| {
        let enough = shares.len() >= ENOUGH;
        median(shares).filter(|_| enough).unwrap_or(f64::NAN)
    }))
}

/// What each bright pixel keeps of its light, for each part of the image.
fn shares_left<P: Pixel>(
    image: ArrayView2<P>,
    variance: ArrayView2<P>,
    science: ArrayView2<P>,
    sources: ArrayView2<bool>,
    parts: usize,
) -> Result<Array2<Vec<f64>>, Error> {
    let (ny, nx) = image.dim();
    check_shape("the variance", variance.dim(), (ny, nx))?;
    check_shape("the science image", science.dim(), (ny, nx))?;
    check_shape("a mask of sources", sources.dim(), (ny, nx))?;
    if parts == 0 || parts > ny.min(nx) {
        return Err(Error::Model(format!(
            "an image of {ny} by {nx} pixels has no {parts} parts a side"
        )));
    }
    let mut shares = Array2::from_elem((parts, parts), Vec::new());
    let images = Zip::indexed(image).and(variance).and(science).and(sources);
    images.for_each(|(y, x), d, variance, light, source| {
        let (d, light) = (d.value(), light.value());
        if *source && d.is_finite() && light > BRIGHT * variance.value().sqrt() {
            shares[[y * parts / ny, x * parts / nx]].push((d / light).abs());
        }
    });
    Ok(shares)
}

pub(crate) fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    if values.len() < 32_768 {
        let middle = values.len() / 2;
        return Some(*values.select_nth_unstable_by(middle, f64::total_cmp).1);
    }
    median_slice(values)
}

#[inline(always)]
fn total_order_key(x: f64) -> u64 {
    let bits = x.to_bits();
    let mask = ((bits as i64) >> 63) as u64;
    bits ^ (mask | (1u64 << 63))
}

/// Exact `f64::total_cmp` median of a read-only slice via parallel 2-stage 11-bit radix
/// bucketing (avoids copying and single-threaded `select_nth` on large arrays).
pub(crate) fn median_slice(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let target = values.len() / 2;
    if values.len() < 32_768 {
        let mut copy = values.to_vec();
        return Some(*copy.select_nth_unstable_by(target, f64::total_cmp).1);
    }
    const BITS: usize = 11;
    const BUCKETS: usize = 1 << BITS;
    const MASK: u64 = (BUCKETS as u64) - 1;
    const CHUNK: usize = 16_384;

    let hists: Vec<Vec<u32>> = values
        .par_chunks(CHUNK)
        .map(|chunk| {
            let mut h = vec![0u32; BUCKETS];
            for &v in chunk {
                h[(total_order_key(v) >> (64 - BITS)) as usize] += 1;
            }
            h
        })
        .collect();
    let mut total = [0usize; BUCKETS];
    for h in hists {
        for (dst, src) in total.iter_mut().zip(h) {
            *dst += src as usize;
        }
    }
    let mut prefix = 0usize;
    let mut b1 = 0usize;
    for (i, &c) in total.iter().enumerate() {
        if prefix + c > target {
            b1 = i;
            break;
        }
        prefix += c;
    }
    let rem1 = target - prefix;
    let b1_u64 = b1 as u64;
    if total[b1] <= 32_768 {
        let mut buf: Vec<f64> = values
            .par_iter()
            .copied()
            .filter(|&v| (total_order_key(v) >> (64 - BITS)) == b1_u64)
            .collect();
        return Some(*buf.select_nth_unstable_by(rem1, f64::total_cmp).1);
    }

    let shift2 = 64 - 2 * BITS;
    let hists2: Vec<Vec<u32>> = values
        .par_chunks(CHUNK)
        .map(|chunk| {
            let mut h = vec![0u32; BUCKETS];
            for &v in chunk {
                let k = total_order_key(v);
                if (k >> (64 - BITS)) == b1_u64 {
                    h[((k >> shift2) & MASK) as usize] += 1;
                }
            }
            h
        })
        .collect();
    let mut total2 = [0usize; BUCKETS];
    for h in hists2 {
        for (dst, src) in total2.iter_mut().zip(h) {
            *dst += src as usize;
        }
    }
    let mut prefix2 = 0usize;
    let mut b2 = 0usize;
    for (i, &c) in total2.iter().enumerate() {
        if prefix2 + c > rem1 {
            b2 = i;
            break;
        }
        prefix2 += c;
    }
    let rem2 = rem1 - prefix2;
    let prefix_key = (b1_u64 << BITS) | (b2 as u64);
    let mut buf: Vec<f64> = values
        .par_iter()
        .copied()
        .filter(|&v| (total_order_key(v) >> shift2) == prefix_key)
        .collect();
    Some(*buf.select_nth_unstable_by(rem2, f64::total_cmp).1)
}

/// The steps of [`subtract_pair`] up to the fit and the subtraction. The noise
/// can then be decorrelated in a part of the image alone.
pub fn match_pair<'a, P: Pixel>(
    model: &Model,
    science: &Exposure<'a, P>,
    reference: &Exposure<P>,
    to_reference: Option<&Mapping>,
    interpolation: Interpolation,
    changes: Option<&Changes>,
) -> Result<MatchedPair<'a, P>, Error> {
    match_by(
        model,
        true,
        science,
        reference,
        to_reference,
        interpolation,
        changes,
    )
}

/// [`match_pair`] without a fit, for images on the same flux scale with too few
/// sources to fit a kernel: each is convolved with the PSF of the other alone.
pub fn match_calibrated_pair<'a, P: Pixel>(
    science: &Exposure<'a, P>,
    reference: &Exposure<P>,
    to_reference: Option<&Mapping>,
    interpolation: Interpolation,
) -> Result<MatchedPair<'a, P>, Error> {
    let model = Model {
        half_width: 1,
        kernel: Basis::Polynomial { degree: 0 },
        scaling: Scaling::Constant,
        background: None,
        regularization: None,
    };
    match_by(
        &model,
        false,
        science,
        reference,
        to_reference,
        interpolation,
        None,
    )
}

fn match_by<'a, P: Pixel>(
    model: &Model,
    is_fitted: bool,
    science: &Exposure<'a, P>,
    reference: &Exposure<P>,
    to_reference: Option<&Mapping>,
    interpolation: Interpolation,
    changes: Option<&Changes>,
) -> Result<MatchedPair<'a, P>, Error> {
    check_pair(science, reference, to_reference)?;
    let shape = science.image.dim();
    let center = [shape.0, shape.1].map(|n| (n as f64 - 1.0) / 2.0);
    let (mut filled_reference, variance, sources) = match to_reference {
        Some(map) => map.resample_exposure(
            reference.image,
            reference.variance,
            reference.sources,
            interpolation,
            SOURCE_SHARE,
        ),
        None => (
            reference.image.to_owned(),
            reference.variance.to_owned(),
            reference.sources.to_owned(),
        ),
    };
    let [science_psf, reference_psf] = psfs(science, reference, to_reference, interpolation);
    let half = |psf: &Array2<f64>| psf.nrows().max(psf.ncols()) / 2;
    let mut filled_science = science.image.to_owned();
    let missing_science = fill_in_place(&mut filled_science, half(&reference_psf));
    let mut missing = fill_in_place(&mut filled_reference, half(&science_psf));
    // The images end this far from their edges, so that no light is cut off when
    // it is spread by the convolutions. The noise filter would amplify the cut.
    let border = half(&science_psf) + model.half_width;
    clear(&mut filled_science, border, P::from_value(0.0));
    clear(&mut filled_reference, border, P::from_value(0.0));
    let edge = border + half(&science_psf);
    let ratio = brightness_ratio(
        [&filled_science, &filled_reference],
        [&missing_science, &missing],
        [science.sources, sources.view()],
    );
    let assumed = [
        Assumed::new(
            &missing_science,
            &filled_science,
            (&filled_reference, ratio),
            &reference_psf,
        ),
        Assumed::new(
            &missing,
            &filled_reference,
            (&filled_science, ratio.recip()),
            &science_psf,
        ),
    ];
    // In double precision, because the noise filter amplifies rounding errors.
    let matched_science = convolve_filled::<_, f64>(filled_science.view(), reference_psf.view())?;
    drop(filled_science);
    let matched_reference = convolve_filled::<_, f64>(filled_reference.view(), science_psf.view())?;
    drop(filled_reference);
    let mut fit_pixels = Array2::from_elem(shape, false);
    fit_pixels
        .axis_iter_mut(Axis(0))
        .into_par_iter()
        .enumerate()
        .filter(|(y, _)| *y >= edge && y + edge < shape.0)
        .for_each_init(
            || {
                (
                    vec![0.0; shape.1],
                    vec![0.0; shape.1],
                    vec![0usize; shape.1],
                )
            },
            |(in_science, in_reference, reach), (y, mut row)| {
                // One past the last source pixel up to each column.
                reach.fill(0);
                let mut last = 0;
                for x in edge..shape.1.saturating_sub(edge) {
                    row[x] = science.sources[[y, x]] && sources[[y, x]];
                    last = if row[x] { x + 1 } else { last };
                    reach[x] = last;
                }
                if last == 0 {
                    return;
                }
                reach[shape.1.saturating_sub(edge)..].fill(last);
                assumed[0].row(y, reach, in_science);
                assumed[1].row(y, reach, in_reference);
                for x in edge..last {
                    row[x] &=
                        in_science[x] < science.sky_sigma && in_reference[x] < reference.sky_sigma;
                }
            },
        );
    drop((assumed, sources));
    let hw = model.half_width;
    let (ny, nx) = shape;
    let is_edge = |y: usize, x: usize| y < hw || x < hw || y + hw >= ny || x + hw >= nx;
    let grid = [ny, nx].map(|n| fast_size(n + 2 * hw));
    let system = System::new(model, [ny, nx], grid);
    let n_unknowns = system.unknowns.len();
    let cols = n_unknowns + 1;

    let collect_mask_pixels = |mask: &Array2<bool>| -> Vec<([usize; 2], f64)> {
        let rows: Vec<Vec<([usize; 2], f64)>> = mask
            .axis_iter(Axis(0))
            .into_par_iter()
            .enumerate()
            .map(|(y, row)| {
                let mut out = Vec::new();
                if y >= hw && y + hw < ny {
                    for x in hw..nx.saturating_sub(hw) {
                        if row[x] {
                            out.push(([y, x], 1.0));
                        }
                    }
                }
                out
            })
            .collect();
        let total: usize = rows.iter().map(Vec::len).sum();
        let mut out = Vec::with_capacity(total);
        for r in rows {
            out.extend(r);
        }
        out
    };

    let subtract_edge_nan = |solution: Solution, fitted_count: usize| -> Difference<f64> {
        let mut image = solution.subtract_with_system(
            &system,
            matched_reference.view(),
            matched_science.view(),
        );
        clear(&mut image, hw, f64::NAN);
        Difference {
            image,
            solution,
            fitted: fitted_count,
        }
    };

    let fit_fallback = |pixels: &Array2<bool>| {
        let reference = matched_reference.view();
        if is_fitted {
            let science = matched_science.view();
            return difference_of_filled(model, reference.into(), science, pixels.clone());
        }
        let solution = Solution::unchanged(model, shape.into());
        Ok(Difference {
            image: solution.subtract(reference, matched_science.view())?,
            solution,
            fitted: 0,
        })
    };

    let kernel =
        |solution: &Solution| compose(science_psf.view(), solution.kernel_at(center).view());

    let mut exact_sums: Option<(Vec<f64>, Vec<f64>)> = None;
    let mut d = if !is_fitted {
        fit_fallback(&fit_pixels)?
    } else {
        // Compute exact normal sums when affordable so Changes refits can downdate incrementally.
        let initial_pixels = collect_mask_pixels(&fit_pixels);
        let affordable = system.affordable_pixels();
        if !initial_pixels.is_empty() && initial_pixels.len() <= affordable {
            let sums = system.normal_sums(
                matched_reference.view(),
                matched_science.view(),
                &initial_pixels,
            );
            let normal = WeightedNormal::new(&sums, n_unknowns, true);
            match model.fit_sums(&system, [ny, nx], normal, initial_pixels.len() as f64)? {
                Some(solution) => {
                    let diag: Vec<f64> = (0..n_unknowns).map(|i| sums[i * cols + i]).collect();
                    exact_sums = Some((sums, diag));
                    subtract_edge_nan(solution, initial_pixels.len())
                }
                None => fit_fallback(&fit_pixels)?,
            }
        } else {
            fit_fallback(&fit_pixels)?
        }
    };

    let usable = d.fitted;
    if let Some(changes) = changes {
        let search = Search::new(changes, &science_psf, &reference_psf);
        // Without the others, whose values are partly made up.
        let smooth = |image: &Array2<f64>| {
            let value = |at| if fit_pixels[at] { image[at] } else { 0.0 };
            smoothed(shape, &search.taper, value)
        };
        let light = smooth(&matched_science);
        let mut fitted = fit_pixels.clone();
        for round in 0..REPEATS {
            let variances = search.variances(&reference_psf, &kernel(&d.solution));
            let differences = smooth(&d.image);
            let noise = |a: P, b: P| variances[0] * a.value() + variances[1] * b.value();
            let images = || {
                let variances = Zip::from(&science.variance).and(&variance);
                variances.and(&light).and(&differences)
            };
            let mut shares: Vec<f64> = (0..ny)
                .into_par_iter()
                .flat_map_iter(|y| {
                    let s_var = science.variance.row(y);
                    let r_var = variance.row(y);
                    let l_row = light.row(y);
                    let d_row = differences.row(y);
                    let f_row = fit_pixels.row(y);
                    let mut local = Vec::new();
                    for x in 0..nx {
                        if f_row[x] {
                            let lv = f64::from(l_row[x]);
                            if search.share * lv * lv > noise(s_var[x], r_var[x]) {
                                local.push(f64::from(d_row[x]) / lv);
                            }
                        }
                    }
                    local
                })
                .collect();
            let (usual, share) = search.usual(&mut shares, usable);
            let changed = images().par_map_collect(|a, b, light, d| {
                let (light, d) = (f64::from(*light), f64::from(*d));
                (d - usual * light).powi(2) > noise(*a, *b) + share * light * light
            });
            let mut kept = grow(changed.view(), search.reach);
            Zip::from(&mut kept)
                .and(&fit_pixels)
                .par_for_each(|near, fit| *near = *fit && !*near);
            let (left, differ) = (0..ny)
                .into_par_iter()
                .map(|y| {
                    let k_row = kept.row(y);
                    let f_row = fitted.row(y);
                    let mut l = 0usize;
                    let mut diff = 0usize;
                    for x in 0..nx {
                        l += usize::from(k_row[x]);
                        diff += usize::from(k_row[x] != f_row[x]);
                    }
                    (l, diff)
                })
                .reduce(|| (0, 0), |(l1, d1), (l2, d2)| (l1 + l2, d1 + d2));
            if differ <= settled(round, usable) || 2 * left < usable {
                break;
            }

            // Incremental normal-equation downdate when we have exact sums and small symmetric difference.
            let mut refit_done = false;
            if let Some((ref mut sums, ref init_diag)) = exact_sums {
                if differ * 4 < left {
                    let (removed_rows, added_rows): (Vec<_>, Vec<_>) = (hw..ny.saturating_sub(hw))
                        .into_par_iter()
                        .map(|y| {
                            let k_row = kept.row(y);
                            let f_row = fitted.row(y);
                            let mut rem = Vec::new();
                            let mut add = Vec::new();
                            for x in hw..nx.saturating_sub(hw) {
                                let k = k_row[x];
                                let f = f_row[x];
                                if f && !k {
                                    rem.push(([y, x], 1.0));
                                } else if !f && k {
                                    add.push(([y, x], 1.0));
                                }
                            }
                            (rem, add)
                        })
                        .unzip();
                    let removed: Vec<_> = removed_rows.into_iter().flatten().collect();
                    let added: Vec<_> = added_rows.into_iter().flatten().collect();
                    if !removed.is_empty() {
                        let sub = system.normal_sums(
                            matched_reference.view(),
                            matched_science.view(),
                            &removed,
                        );
                        for (s, v) in sums.iter_mut().zip(sub) {
                            *s -= v;
                        }
                    }
                    if !added.is_empty() {
                        let add = system.normal_sums(
                            matched_reference.view(),
                            matched_science.view(),
                            &added,
                        );
                        for (s, v) in sums.iter_mut().zip(add) {
                            *s += v;
                        }
                    }
                    let safe = (0..n_unknowns).all(|i| {
                        sums[i * cols + i] > 0.1 * init_diag[i] && sums[i * cols + i] > 0.0
                    });
                    if safe {
                        let normal = WeightedNormal::new(sums, n_unknowns, true);
                        let fitted_count = left
                            - (0..ny)
                                .into_par_iter()
                                .map(|y| {
                                    let row = kept.row(y);
                                    let mut c = 0usize;
                                    for x in 0..nx {
                                        if row[x] && is_edge(y, x) {
                                            c += 1;
                                        }
                                    }
                                    c
                                })
                                .sum::<usize>();
                        if let Some(solution) =
                            model.fit_sums(&system, [ny, nx], normal, fitted_count as f64)?
                        {
                            d = subtract_edge_nan(solution, fitted_count);
                            refit_done = true;
                        }
                    }
                    if !refit_done {
                        exact_sums = None;
                    }
                } else {
                    exact_sums = None;
                }
            }
            if !refit_done {
                d = fit_fallback(&kept)?;
            }
            fitted = kept;
        }
    }
    drop(matched_reference);
    missing.zip_mut_with(&missing_science, |a, b| *a |= b);
    clear(&mut missing, edge, true);

    let reference_kernel = kernel(&d.solution);
    Ok(MatchedPair {
        image: d.image,
        variances: [science.variance.into(), variance.into()],
        missing,
        science: matched_science,
        missing_science,
        solution: d.solution,
        fitted: d.fitted,
        changed: usable - d.fitted,
        noise: [
            (science.sky_sigma, reference_psf),
            (reference.sky_sigma, reference_kernel),
        ],
    })
}

/// How to find [`Changes`]. Smoothed to the width of their stars, the images show
/// how much the light of a source changed, whatever happened to its shape.
#[derive(Debug, Clone)]
pub(crate) struct Search {
    pub taper: Vec<f64>,
    /// The squares of the limits.
    pub sigma: f64,
    pub share: f64,
    /// How far around the pixels that show a change to leave others out.
    pub reach: usize,
}

impl Search {
    pub fn new(changes: &Changes, science_psf: &Array2<f64>, reference_psf: &Array2<f64>) -> Self {
        let radius = psf_radius(compose(science_psf.view(), reference_psf.view()).view());
        Search {
            taper: taper(radius / 2.0),
            sigma: changes.sigma * changes.sigma,
            share: changes.share * changes.share,
            reach: radius.ceil() as usize,
        }
    }

    /// What to multiply the variances of the images with for the square of the
    /// limit that noise sets, given what each was convolved with. The variance is
    /// taken to be the same as far as that reaches.
    pub fn variances(&self, science: &Array2<f64>, reference: &Array2<f64>) -> [f64; 2] {
        let taper = ArrayView2::from_shape((1, self.taper.len()), &self.taper).expect("a row");
        let taper = compose(taper, taper.t());
        [science, reference].map(|kernel| {
            let kernel = compose(kernel.view(), taper.view());
            self.sigma * kernel.iter().map(|v| v * v).sum::<f64>()
        })
    }

    /// The usual residual relative to the light, and the square of the least
    /// change from it, given those of sources so bright that this is their limit.
    /// A few bright pixels among all that are fitted do not tell what is usual.
    fn usual(&self, residuals: &mut [f64], pixels: usize) -> (f64, f64) {
        if residuals.len() <= pixels / 100 {
            return (0.0, self.share);
        }
        let middle = residuals.len() / 2;
        let median = |values: &mut [f64]| *values.select_nth_unstable_by(middle, f64::total_cmp).1;
        let usual = median(residuals);
        residuals.iter_mut().for_each(|v| *v = (*v - usual).abs());
        (usual, self.share.max((UNUSUAL * median(residuals)).powi(2)))
    }
}

pub(crate) fn check_pair<P: Pixel>(
    science: &Exposure<P>,
    reference: &Exposure<P>,
    to_reference: Option<&Mapping>,
) -> Result<(), Error> {
    let shape = science.image.dim();
    if let Some(map) = to_reference {
        check_shape("the mapping", map.shape, shape)?;
    }
    let check = |exposure: &Exposure<P>, expected| {
        check_shape("an image of the pair", exposure.image.dim(), expected)?;
        check_shape("a variance image", exposure.variance.dim(), expected)?;
        check_shape("a mask of sources", exposure.sources.dim(), expected)
    };
    check(science, shape)?;
    check(
        reference,
        to_reference.map_or(shape, |_| reference.image.dim()),
    )
}

/// Both PSFs at the centre of the science image, on its pixels and of unit sum.
pub(crate) fn psfs<P>(
    science: &Exposure<P>,
    reference: &Exposure<P>,
    to_reference: Option<&Mapping>,
    interpolation: Interpolation,
) -> [Array2<f64>; 2] {
    let (ny, nx) = science.image.dim();
    let center = [ny, nx].map(|n| (n as f64 - 1.0) / 2.0);
    let psf = match to_reference {
        Some(map) => map.resample_psf(reference.psf, center, interpolation),
        None => reference.psf.to_owned(),
    };
    [science.psf, psf.view()].map(|psf| psf.as_standard_layout().into_owned() / psf.sum())
}

/// A pair whose reference is subtracted, before the decorrelation.
pub struct MatchedPair<'a, P: Pixel> {
    pub solution: Solution,
    /// The number of pixels that entered the fit.
    pub fitted: usize,
    /// The number left out of it as they changed.
    pub changed: usize,
    image: Array2<f64>,
    /// Pixels to take out after the noise filter, which would spread their edges.
    missing: Array2<bool>,
    /// Of the science image and of the aligned reference.
    variances: [CowArray<'a, P, Ix2>; 2],
    science: Array2<f64>,
    missing_science: Array2<bool>,
    /// The noise of each image and the kernel it was convolved with.
    noise: [(f64, Array2<f64>); 2],
}

impl<P: Pixel> MatchedPair<'_, P> {
    fn noise(&self) -> [NoisePart<'_>; 2] {
        self.noise.each_ref().map(|(sigma, kernel)| NoisePart {
            sigma: *sigma,
            kernel: Some(kernel.view()),
        })
    }

    pub fn decorrelate(self) -> Result<PairDifference<P>, Error> {
        let decorrelation = Decorrelation::new(self.image.dim(), &self.noise())?;
        let mut image = decorrelation.decorrelated(self.image.into())?;
        keep_missing(&mut image, &self.missing);
        let mut science = decorrelation.decorrelated(self.science.into())?;
        keep_missing(&mut science, &self.missing_science);
        let [(_, reference_psf), _] = self.noise;
        Ok(PairDifference {
            image,
            variance: decorrelation.variance_of(self.variances.into())?,
            science,
            solution: self.solution,
            fitted: self.fitted,
            changed: self.changed,
            reference_psf,
            decorrelation,
        })
    }

    /// The part of [`decorrelate`](Self::decorrelate)'s images on the given rows
    /// and columns. It takes less time where the stars are narrow; with broad ones
    /// the filter needs the whole image.
    pub fn decorrelate_part(
        &self,
        rows: Range<usize>,
        columns: Range<usize>,
    ) -> Result<PairDifference<P>, Error> {
        let (ny, nx) = self.image.dim();
        let margin = Decorrelation::margin(&self.noise())?.unwrap_or(ny.max(nx));
        let wide = |r: &Range<usize>, n| r.start.saturating_sub(margin)..(r.end + margin).min(n);
        let around = s![wide(&rows, ny), wide(&columns, nx)];
        let part = s![
            rows.start - wide(&rows, ny).start..rows.end - wide(&rows, ny).start,
            columns.start - wide(&columns, nx).start..columns.end - wide(&columns, nx).start
        ];
        let image = self.image.slice(around);
        let decorrelation = Decorrelation::new(image.dim(), &self.noise())?;
        let cut = |image: Array2<P>| image.slice(part).to_owned();
        let mut image = cut(decorrelation.decorrelated(image.into())?);
        let variances = self.variances.each_ref().map(|v| v.slice(around));
        let mut science = cut(decorrelation.decorrelated(self.science.slice(around).into())?);
        let missing = |of: &Array2<bool>| of.slice(s![rows.clone(), columns.clone()]).to_owned();
        keep_missing(&mut image, &missing(&self.missing));
        keep_missing(&mut science, &missing(&self.missing_science));
        Ok(PairDifference {
            image,
            variance: cut(decorrelation.variance(&variances)?),
            science,
            solution: self.solution.clone(),
            fitted: self.fitted,
            changed: self.changed,
            reference_psf: self.noise[0].1.clone(),
            decorrelation,
        })
    }
}

/// About how much brighter the sources of the first image are, from the pixels
/// that both images have.
fn brightness_ratio<P: Pixel>(
    images: [&Array2<P>; 2],
    missing: [&Array2<bool>; 2],
    sources: [ArrayView2<bool>; 2],
) -> f64 {
    let (ny, nx) = images[0].dim();
    let rows: Vec<_> = (0..ny)
        .into_par_iter()
        .map(|y| {
            let s0 = sources[0].row(y);
            let s1 = sources[1].row(y);
            let m0 = missing[0].row(y);
            let m1 = missing[1].row(y);
            let i0 = images[0].row(y);
            let i1 = images[1].row(y);
            let (mut a, mut b) = (0.0, 0.0);
            for x in 0..nx {
                if s0[x] && s1[x] && !m0[x] && !m1[x] {
                    a += i0[x].value();
                    b += i1[x].value();
                }
            }
            (a, b)
        })
        .collect();
    // In the order of the rows, so that it rounds in the same way each time.
    let (l0, l1) = rows
        .iter()
        .fold((0.0, 0.0), |(a, b), row| (a + row.0, b + row.1));
    if l0 > 0.0 && l1 > 0.0 { l0 / l1 } else { 1.0 }
}

/// The light assumed for the missing pixels of an image, which a convolution
/// then spreads.
struct Assumed<'a> {
    /// The place in its row and the size of each value, row by row.
    values: Vec<Vec<(usize, f64)>>,
    psf: &'a Array2<f64>,
}

impl<'a> Assumed<'a> {
    /// The `other` image, times its factor, may show a star that is hidden here.
    fn new<P: Pixel>(
        missing: &Array2<bool>,
        filled: &Array2<P>,
        (other, factor): (&Array2<P>, f64),
        psf: &'a Array2<f64>,
    ) -> Self {
        let rows = missing.axis_iter(Axis(0)).into_par_iter();
        let values = rows
            .enumerate()
            .map(|(y, row)| {
                let light = |x| {
                    let there = factor * other[[y, x]].value();
                    filled[[y, x]].value().abs().max(there.abs())
                };
                let holes = row.iter().enumerate().filter(|(_, missing)| **missing);
                let values = holes.map(|(x, _)| (x, light(x)));
                values.filter(|(_, light)| *light != 0.0).collect()
            })
            .collect();
        Assumed { values, psf }
    }

    /// How much of the light in row `y` of the convolved image is assumed, at
    /// the pixels asked for: `reach[x]` is one past the last of them up to `x`.
    fn row(&self, y: usize, reach: &[usize], out: &mut [f64]) {
        out.fill(0.0);
        let (above, left) = (self.psf.nrows() / 2, self.psf.ncols() / 2);
        for (i, taps) in self.psf.rows().into_iter().enumerate() {
            let Some(from) = (y + above).checked_sub(i) else {
                break;
            };
            let taps = taps.to_slice().expect("the PSF is stored row by row");
            for &(x, value) in self.values.get(from).into_iter().flatten() {
                let first = x.saturating_sub(left);
                if reach[(x + left).min(out.len() - 1)] <= first {
                    continue;
                }
                let taps = &taps[first + left - x..];
                for (out, tap) in out[first..].iter_mut().zip(taps) {
                    *out += value * tap;
                }
            }
        }
    }
}

/// Sets the pixels closer than `border` to an edge.
fn clear<T: Copy>(image: &mut Array2<T>, border: usize, value: T) {
    let (ny, nx) = image.dim();
    if border == 0 {
        return;
    }
    if 2 * border >= ny || 2 * border >= nx {
        image.fill(value);
        return;
    }
    image.slice_mut(s![..border, ..]).fill(value);
    image.slice_mut(s![ny - border.., ..]).fill(value);
    image
        .slice_mut(s![border..ny - border, ..border])
        .fill(value);
    image
        .slice_mut(s![border..ny - border, nx - border..])
        .fill(value);
}
