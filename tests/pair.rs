//! The whole chain on simulated images whose truth is known.

use ndarray::{Array2, s};
use skydiff::{
    Basis, Changes, Exposure, Interpolation, Layer, Mapping, Model, Scaling, Stack,
    check_transients, find_cosmic_rays, match_pair, near, psf_flux, residual, residuals,
    subtract_pair,
};

const SIZE: usize = 400;
/// `[y, x]` in the science image, and flux.
const TRANSIENT: ([f64; 2], f64) = ([211.3, 187.6], 400.0);

/// Repeatable noise, by xorshift and Box and Muller's transform.
struct Random(u64);

impl Random {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn normal(&mut self) -> f64 {
        let radius = (-2.0 * (1.0 - self.uniform()).ln()).sqrt();
        radius * (std::f64::consts::TAU * self.uniform()).cos()
    }
}

/// A Gaussian PSF of unit flux.
fn star(offset: [f64; 2], sigma: f64) -> f64 {
    let r2 = offset[0].powi(2) + offset[1].powi(2);
    (-r2 / 2.0 / sigma.powi(2)).exp() / std::f64::consts::TAU / sigma.powi(2)
}

fn psf(offset: [f64; 2], sigma: f64) -> Array2<f64> {
    Array2::from_shape_fn((25, 25), |(y, x)| {
        star(
            [y as f64 - 12.0 - offset[0], x as f64 - 12.0 - offset[1]],
            sigma,
        )
    })
}

struct Image {
    pixels: Array2<f64>,
    variance: Array2<f64>,
    sources: Array2<bool>,
    psf: Array2<f64>,
    sigma: f64,
}

impl Image {
    fn new(stars: &[([f64; 2], f64)], width: f64, sigma: f64, random: &mut Random) -> Image {
        let mut clean = Array2::<f64>::zeros((SIZE, SIZE));
        for (at, flux) in stars {
            let range = |c: f64| (c as usize).saturating_sub(12)..(c as usize + 14).min(SIZE);
            for y in range(at[0].max(0.0)) {
                for x in range(at[1].max(0.0)) {
                    clean[[y, x]] += flux * star([y as f64 - at[0], x as f64 - at[1]], width);
                }
            }
        }
        let variance = clean.mapv(|v| sigma * sigma + 0.02 * v);
        Image {
            pixels: &clean + &variance.mapv(|v| v.sqrt() * random.normal()),
            sources: near(clean.mapv(|v| v > 3.0 * sigma).view(), 2),
            variance,
            psf: psf([0.0, 0.0], width),
            sigma,
        }
    }

    fn exposure(&self) -> Exposure<'_> {
        Exposure {
            image: self.pixels.view(),
            variance: self.variance.view(),
            psf: self.psf.view(),
            sky_sigma: self.sigma,
            sources: self.sources.view(),
        }
    }
}

#[test]
fn a_transient_keeps_its_flux_and_the_noise_is_as_predicted() {
    let mut random = Random(88172645463325252);
    let (sin, cos) = 0.4_f64.sin_cos();
    let turn = |[y, x]: [f64; 2]| {
        let (y, x) = (y - 200.0, x - 200.0);
        [203.2 + cos * y + sin * x, 198.7 - sin * y + cos * x]
    };
    let mut stars: Vec<([f64; 2], f64)> = (0..250)
        .map(|_| {
            let at = [random.uniform(), random.uniform()].map(|u| u * SIZE as f64);
            (at, 10f64.powf(2.0 + 1.5 * random.uniform()))
        })
        .collect();
    let there: Vec<_> = stars.iter().map(|&(at, f)| (turn(at), f / 0.8)).collect();
    let mut reference = Image::new(&there, 1.3, 1.0, &mut random);
    stars.push(TRANSIENT);
    let mut science = Image::new(&stars, 1.5, 1.4, &mut random);
    let there = turn(TRANSIENT.0);
    for (image, source) in [(&mut science, TRANSIENT.0), (&mut reference, there)] {
        for _ in 0..1600 {
            let at = [random.uniform(), random.uniform()].map(|u| (u * SIZE as f64) as usize);
            if (0..2).any(|i| (at[i] as f64 - source[i]).abs() > 12.0) {
                image.pixels[at] = f64::NAN;
            }
        }
    }
    // The transient's own pixels must not steer the fit.
    science
        .sources
        .slice_mut(s![200..224, 176..200])
        .fill(false);

    let model = Model {
        half_width: 2,
        kernel: Basis::Polynomial { degree: 0 },
        scaling: Scaling::Constant,
        background: None,
        regularization: None,
    };
    let map = Mapping::new((SIZE, SIZE), |p| Some(turn(p)));
    let d = subtract_pair(
        &model,
        &science.exposure(),
        &reference.exposure(),
        Some(&map),
        Interpolation::Bilinear,
        None,
    )
    .unwrap();
    let scale = d.solution.scale_at([200.0, 200.0]);
    assert!((scale - 0.8).abs() < 0.01, "flux scale {scale}");

    let ([y, x], flux) = TRANSIENT;
    let phase = [y - y.round(), x - x.round()];
    let psf = d.psf(psf(phase, 1.5).view()).unwrap();
    let (found, error) = psf_flux(d.image.view(), d.variance.view(), psf.view()).unwrap();
    let at = [y.round() as usize, x.round() as usize];
    let miss = (found[at] - flux) / error[at];
    assert!(
        miss.abs() < 3.0 && error[at] < 15.0,
        "{miss} sigma, error {}",
        error[at]
    );

    // Everywhere else the fluxes scatter around zero as their errors say.
    let missing = near(d.image.mapv(|v| v.is_nan()).view(), 3);
    let mut ratios: Vec<f64> = found
        .indexed_iter()
        .filter(|((y, x), _)| {
            let far = y.abs_diff(at[0]).max(x.abs_diff(at[1])) > 12;
            let inside = |v: &usize| (20..SIZE - 20).contains(v);
            far && inside(y) && inside(x) && !missing[[*y, *x]]
        })
        .map(|(p, v)| v / error[p])
        .collect();
    assert!(ratios.len() > 20_000, "{} pixels", ratios.len());
    ratios.sort_by(f64::total_cmp);
    let quantile = |q: f64| ratios[(q * ratios.len() as f64) as usize];
    let (middle, spread) = (quantile(0.5), (quantile(0.841) - quantile(0.159)) / 2.0);
    println!(
        "miss {miss:.2} middle {middle:.3} spread {spread:.3} extremes {:.1} {:.1}",
        ratios[0],
        ratios[ratios.len() - 1]
    );
    assert!(middle.abs() < 0.1, "middle {middle}");
    assert!((spread - 1.0).abs() < 0.1, "spread {spread}");
}

#[test]
fn broad_stars_and_missing_pixels_leave_the_noise_as_predicted_up_to_the_border() {
    let mut random = Random(2463534242);
    let stars: Vec<([f64; 2], f64)> = (0..150)
        .map(|_| {
            let at = [random.uniform(), random.uniform()].map(|u| u * SIZE as f64);
            (at, 10f64.powf(2.5 + 1.5 * random.uniform()))
        })
        .collect();
    // A sky level that is not quite zero shows where light is cut off.
    let mut reference = Image::new(&stars, 1.9, 1.0, &mut random);
    let mut science = Image::new(&stars, 2.2, 1.4, &mut random);
    reference.pixels += 1.5;
    science.pixels += 1.5;
    reference.pixels.slice_mut(s![.., ..30]).fill(f64::NAN);
    science
        .pixels
        .slice_mut(s![150..153, 60..340])
        .fill(f64::NAN);

    let model = Model {
        half_width: 1,
        kernel: Basis::Polynomial { degree: 0 },
        scaling: Scaling::Constant,
        background: Some(Basis::Polynomial { degree: 0 }),
        regularization: None,
    };
    let d = subtract_pair(
        &model,
        &science.exposure(),
        &reference.exposure(),
        None,
        Interpolation::Bilinear,
        None,
    )
    .unwrap();

    let border = 2 * 12 + model.half_width;
    assert!(d.image[[border - 1, 200]].is_nan() && d.image[[border, 200]].is_finite());
    let inside = d.psf(science.psf.view()).unwrap();
    let (flux, error) = psf_flux(d.image.view(), d.variance.view(), inside.view()).unwrap();
    let bright = near((&science.sources | &reference.sources).view(), 4);
    let gone = near(d.image.mapv(|v| v.is_nan()).view(), 12);
    let spread = |wanted: &dyn Fn(usize, usize) -> bool| {
        let mut values: Vec<f64> = flux
            .indexed_iter()
            .filter(|((y, x), v)| v.is_finite() && !bright[[*y, *x]] && wanted(*y, *x))
            .map(|(p, v)| (v / error[p]).abs())
            .collect();
        assert!(values.len() > 1000, "{} pixels", values.len());
        values.sort_by(f64::total_cmp);
        1.4826 * values[values.len() / 2]
    };
    let far = spread(&|y, x| !gone[[y, x]]);
    let close = spread(&|y, x| gone[[y, x]]);
    println!("spread {far:.3}, near missing pixels {close:.3}");
    assert!((far - 1.0).abs() < 0.05, "spread {far}");
    assert!((close - 1.0).abs() < 0.15, "near missing pixels {close}");
}

#[test]
fn a_part_and_single_precision_give_the_same_difference() {
    // The noise filter reaches across the whole image where the stars are broad.
    for widths in [[1.0, 1.1], [1.9, 2.2]] {
        let mut random = Random(1181783497276652981);
        let stars: Vec<([f64; 2], f64)> = (0..200)
            .map(|_| {
                let at = [random.uniform(), random.uniform()].map(|u| u * SIZE as f64);
                (at, 10f64.powf(2.0 + 1.5 * random.uniform()))
            })
            .collect();
        let reference = Image::new(&stars, widths[0], 1.0, &mut random);
        let mut science = Image::new(&stars, widths[1], 1.4, &mut random);
        science.pixels.slice_mut(s![220..224, ..]).fill(f64::NAN);
        let model = Model {
            half_width: 1,
            kernel: Basis::Polynomial { degree: 1 },
            scaling: Scaling::Constant,
            background: None,
            regularization: None,
        };
        let bilinear = Interpolation::Bilinear;
        let pair = [&science, &reference].map(Image::exposure);
        let whole = match_pair(&model, &pair[0], &pair[1], None, bilinear, None).unwrap();
        // One reaches the empty border, the other the missing rows.
        let parts = [(0..60, 340..400), (190..240, 100..171)].map(|(rows, columns)| {
            let part = whole.decorrelate_part(rows.clone(), columns.clone());
            (s![rows, columns], part.unwrap())
        });
        let whole = whole.decorrelate().unwrap();
        let largest = |a: &Array2<f64>, b: &Array2<f64>| {
            assert_eq!(a.mapv(f64::is_nan), b.mapv(f64::is_nan));
            (a - b).iter().map(|v| v.abs()).fold(0.0, f64::max)
        };
        for (at, part) in &parts {
            assert!(part.image.iter().any(|v| v.is_nan()));
            for (whole, part) in [
                (&whole.image, &part.image),
                (&whole.science, &part.science),
                (&whole.variance, &part.variance),
            ] {
                let apart = largest(&whole.slice(at).to_owned(), part);
                assert!(apart < 1e-4, "stars of {widths:?}, a part: {apart:e}");
            }
        }

        let single = |a: &Array2<f64>| a.mapv(|v| v as f32);
        let singles = pair.map(|e| {
            (
                single(&e.image.to_owned()),
                single(&e.variance.to_owned()),
                e,
            )
        });
        let [a, b] = singles.each_ref().map(|(image, variance, e)| Exposure {
            image: image.view(),
            variance: variance.view(),
            psf: e.psf,
            sky_sigma: e.sky_sigma,
            sources: e.sources,
        });
        let single = subtract_pair(&model, &a, &b, None, bilinear, None).unwrap();
        let apart = largest(&whole.image, &single.image.mapv(f64::from));
        assert!(
            apart < 1e-3,
            "stars of {widths:?}, single precision: {apart:e}"
        );
    }
}

#[test]
fn the_number_of_threads_changes_no_bit() {
    let mut random = Random(1414213562373095);
    let stars = random_stars(60, &mut random);
    let images = [1.5, 1.3].map(|sigma| Image::new(&stars, sigma, 1.0, &mut random));
    let model = Model {
        half_width: 1,
        kernel: Basis::Polynomial { degree: 1 },
        scaling: Scaling::Constant,
        background: None,
        regularization: None,
    };
    let run = |threads: usize| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads);
        pool.build().unwrap().install(|| {
            let d = subtract_pair(
                &model,
                &images[0].exposure(),
                &images[1].exposure(),
                None,
                Interpolation::Bilinear,
                Some(&Changes::default()),
            )
            .unwrap();
            let bits = d.image.iter().chain(&d.variance).map(|v| v.to_bits());
            bits.collect::<Vec<_>>()
        })
    };
    let one = run(1);
    for threads in [2, 3, 7, 16] {
        assert!(one == run(threads), "{threads} threads");
    }
}

/// Supernovae in many of the galaxies that the kernel is fitted to.
#[test]
fn a_repeated_fit_leaves_transients_their_light() {
    let mut random = Random(2718281828459045);
    let galaxies: Vec<[f64; 2]> = (0..64)
        .map(|i| [i / 8, i % 8].map(|k| 47.0 + 44.0 * k as f64 + 4.0 * random.uniform()))
        .collect();
    let lit = |at: &[f64; 2]| {
        [(0.0, 0.0), (0.0, 3.0), (3.0, 0.0), (-3.0, 0.0), (0.0, -3.0)]
            .map(|(y, x)| ([at[0] + y, at[1] + x], 800.0))
    };
    let mut stars: Vec<_> = galaxies.iter().flat_map(lit).collect();
    let reference = Image::new(&stars, 1.3, 1.0, &mut random);
    let transients: Vec<_> = galaxies
        .iter()
        .step_by(4)
        .map(|at| ([at[0] + 1.0, at[1] - 1.0], 1000.0))
        .collect();
    stars.extend(&transients);
    let science = Image::new(&stars, 1.5, 1.4, &mut random);
    let model = Model {
        half_width: 1,
        kernel: Basis::Polynomial { degree: 0 },
        scaling: Scaling::Constant,
        background: None,
        regularization: None,
    };
    let measure = |changes: Option<&Changes>| {
        let d = subtract_pair(
            &model,
            &science.exposure(),
            &reference.exposure(),
            None,
            Interpolation::Bilinear,
            changes,
        )
        .unwrap();
        let fluxes = transients.iter().map(|&(at, flux)| {
            let phase = at.map(|v| v - v.round());
            let psf = d.psf(psf(phase, 1.5).view()).unwrap();
            let (found, error) = psf_flux(d.image.view(), d.variance.view(), psf.view()).unwrap();
            let at = at.map(|v| v.round() as usize);
            (found[at] / flux, error[at] / flux)
        });
        let (sum, error2) = fluxes.fold((0.0, 0.0), |(f, e), (found, error)| {
            (f + found, e + error * error)
        });
        let n = transients.len() as f64;
        (sum / n, error2.sqrt() / n, d)
    };
    let (once, _, all) = measure(None);
    let (share, error, d) = measure(Some(&Changes::default()));
    println!("{once:.4} of the light, then {share:.4} +- {error:.4}");
    assert!(once < 0.97 && (share - 1.0).abs() < 3.0 * error);
    assert!((d.solution.scale_at([200.0, 200.0]) - 1.0).abs() < 0.004);
    assert!(all.changed == 0 && d.changed > 1000 && d.changed + d.fitted == all.fitted);

    // Images that differ by noise alone are fitted once.
    let again = Image::new(&stars, 1.5, 1.4, &mut random);
    let pair = (science.exposure(), again.exposure());
    let changes = Some(&Changes::default());
    let d = subtract_pair(
        &model,
        &pair.0,
        &pair.1,
        None,
        Interpolation::Bilinear,
        changes,
    );
    assert!(d.unwrap().changed < 100);
}

/// Star fields that are turned against each other, with a gap in each image and
/// one star in nine half as bright again in the second pair.
#[test]
fn gaps_and_changed_stars_leave_the_flux_scale_right() {
    let mut random = Random(88172645463325252);
    let (sin, cos) = 0.3_f64.sin_cos();
    let turn = |[y, x]: [f64; 2]| {
        let (y, x) = (y - 200.0, x - 200.0);
        [203.2 + cos * y + sin * x, 198.7 - sin * y + cos * x]
    };
    let stars: Vec<([f64; 2], f64)> = (0..270)
        .map(|_| {
            let at = [random.uniform(), random.uniform()].map(|u| u * SIZE as f64);
            (at, 10f64.powf(2.0 + 2.0 * random.uniform()))
        })
        .collect();
    let there: Vec<_> = stars.iter().map(|&(at, f)| (turn(at), f / 0.8)).collect();
    let mut now = stars.clone();
    let bright = now.iter_mut().filter(|star| star.1 > 1000.0);
    bright.step_by(9).for_each(|star| star.1 *= 1.5);
    let mut image = |stars: &[_], width, sigma| {
        let mut image = Image::new(stars, width, sigma, &mut random);
        image.pixels.slice_mut(s![130..150, ..]).fill(f64::NAN);
        image
    };
    let reference = image(&there, 1.0, 1.0);
    let (same, changed) = (image(&stars, 1.1, 1.4), image(&now, 1.1, 1.4));
    let model = Model {
        half_width: 2,
        kernel: Basis::Polynomial { degree: 2 },
        scaling: Scaling::Constant,
        background: None,
        regularization: None,
    };
    let map = Mapping::new((SIZE, SIZE), |p| Some(turn(p)));
    let fit = |science: &Image, changes: Option<&Changes>| {
        let (science, reference) = (science.exposure(), reference.exposure());
        let lanczos = Interpolation::Lanczos3;
        let d = subtract_pair(&model, &science, &reference, Some(&map), lanczos, changes).unwrap();
        let scale = d.solution.scale_at([200.0, 200.0]);
        println!(
            "scale {scale:.4}, {} of {} left out",
            d.changed,
            d.changed + d.fitted
        );
        (
            scale - 0.8,
            d.changed as f64 / (d.changed + d.fitted) as f64,
        )
    };
    let changes = Some(&Changes::default());
    assert!(fit(&same, None).0.abs() < 0.004);
    let (error, share) = fit(&same, changes);
    assert!(error.abs() < 0.004 && share < 0.01);
    assert!(fit(&changed, None).0 > 0.02);
    let (error, share) = fit(&changed, changes);
    assert!(error.abs() < 0.004 && share > 0.02 && share < 0.2);
}

fn random_stars(count: usize, random: &mut Random) -> Vec<([f64; 2], f64)> {
    let mut star = || {
        let at = [random.uniform(), random.uniform()].map(|u| u * SIZE as f64);
        (at, 10f64.powf(2.5 + 2.0 * random.uniform()))
    };
    (0..count).map(|_| star()).collect()
}

const SMALL_KERNEL: Model = Model {
    half_width: 1,
    kernel: Basis::Polynomial { degree: 0 },
    scaling: Scaling::Constant,
    background: None,
    regularization: None,
};

#[test]
fn a_failure_in_one_part_shows_in_its_residual() {
    let mut random = Random(1234567);
    let stars = random_stars(500, &mut random);
    let quarter = |at: [f64; 2]| at[0] < 200.0 && at[1] < 200.0;
    let moved = stars.iter().map(|&([y, x], flux)| {
        let step = if quarter([y, x]) { 3.0 } else { 0.0 };
        ([y, x + step], flux)
    });
    let moved: Vec<_> = moved.collect();
    let reference = Image::new(&moved, 1.3, 1.0, &mut random);
    let mut science = Image::new(&stars, 1.5, 1.4, &mut random);
    // The last part has no sources.
    science.sources.slice_mut(s![300.., 300..]).fill(false);
    let (a, b) = (science.exposure(), reference.exposure());
    // A kernel that varies follows the part that failed, away from the others.
    let model = Model {
        kernel: Basis::Polynomial { degree: 2 },
        ..SMALL_KERNEL
    };
    let changes = Changes::default();
    let d = subtract_pair(
        &model,
        &a,
        &b,
        None,
        Interpolation::Bilinear,
        Some(&changes),
    )
    .unwrap();
    let views = (d.image.view(), d.variance.view(), d.science.view());
    let whole = residual(views.0, views.1, views.2, a.sources).unwrap();
    let parts = residuals(views.0, views.1, views.2, a.sources, 4).unwrap();
    println!("{whole:?} {parts:.3}");
    assert!(whole.unwrap() < 0.2);
    for ((y, x), part) in parts.indexed_iter() {
        if (y, x) == (3, 3) {
            assert!(part.is_nan());
        } else if y < 2 && x < 2 {
            assert!(*part > 0.5, "{y} {x}: {part}");
        } else {
            assert!(*part < 0.15, "{y} {x}: {part}");
        }
    }
}

#[test]
fn cosmic_rays_are_told_from_stars() {
    let mut random = Random(42);
    let stars = random_stars(400, &mut random);
    let mut image = Image::new(&stars, 1.3, 1.0, &mut random);
    let find = |image: &Image| {
        find_cosmic_rays(image.pixels.view(), image.variance.view(), image.psf.view()).unwrap()
    };
    let hits = find(&image).iter().filter(|hit| **hit).count();
    assert!(hits <= 2, "{hits} pixels of stars");

    // A track along a line that is not one of the image's, and lone pixels.
    let track = [[100, 100], [100, 101], [101, 102], [101, 103], [102, 104]];
    let lone = [[250, 60], [300, 333], [0, 200], [399, 399]];
    for p in track.iter().chain(&lone) {
        image.pixels[*p] += 200.0;
    }
    image.pixels[[250, 61]] += 12.0;
    image.pixels[[250, 59]] = f64::NAN;
    let hits = find(&image);
    for p in track.iter().chain(&lone[..2]) {
        assert!(hits[*p], "{p:?}");
    }
}

#[test]
fn peaks_that_holes_and_cosmic_rays_make_are_doubted() {
    let mut random = Random(987654321);
    let stars = random_stars(60, &mut random);
    let source = |at, flux| [stars.clone(), vec![(at, flux)]].concat();
    let shift = |[y, x]: [f64; 2]| [y + 4.0, x - 3.0];
    let new = [120.4, 90.7];
    let gone = [260.2, 310.6];
    let mut science = Image::new(&source(new, 300.0), 1.5, 1.4, &mut random);
    let there = source(gone, 300.0);
    let there: Vec<_> = there.iter().map(|&(at, f)| (shift(at), f)).collect();
    let mut reference = Image::new(&there, 1.3, 1.0, &mut random);
    // What makes a peak, where, and in which image.
    let hits = [([200usize, 200usize], true), ([330, 80], false)];
    let holes = [([60usize, 300usize], false), ([180, 330], true)];
    for ([y, x], in_science) in hits {
        if in_science {
            science.pixels[[y, x]] += 250.0;
        } else {
            reference.pixels[[y + 4, x - 3]] += 250.0;
        }
    }
    for ([y, x], in_science) in holes {
        let (image, at, width) = if in_science {
            (&mut science, [y, x], 1.5)
        } else {
            (&mut reference, [y + 4, x - 3], 1.3)
        };
        for (dy, dx) in (0..25).flat_map(|dy| (0..25).map(move |dx| (dy, dx))) {
            let off = [dy as f64 - 12.0, dx as f64 - 12.0];
            image.pixels[[at[0] + dy - 12, at[1] + dx - 12]] -= 300.0 * star(off, width);
        }
    }
    let map = Mapping::new((SIZE, SIZE), |p| Some(shift(p)));
    let (a, b) = (science.exposure(), reference.exposure());
    let changes = Changes::default();
    let d = subtract_pair(
        &SMALL_KERNEL,
        &a,
        &b,
        Some(&map),
        Interpolation::Bilinear,
        Some(&changes),
    )
    .unwrap();
    let psf = d.psf(a.psf).unwrap();
    let layer = Layer {
        image: d.image.view(),
        variance: d.variance.view(),
        psf: psf.view(),
        scale: 1.0,
        from_stack: None,
        shared: 0.0,
    };
    let stack = Stack::new((SIZE, SIZE), &[layer], None).unwrap();
    let found = stack.find_transients(&[layer], 6.0).unwrap();
    let doubts = check_transients(&found, &a, &b, Some(&map)).unwrap();
    let at = |place: [f64; 2]| {
        let near = |p: [f64; 2]| (p[0] - place[0]).hypot(p[1] - place[1]) < 1.5;
        let i = found.iter().position(|d| near(d.position));
        let i = i.unwrap_or_else(|| panic!("nothing at {place:?}"));
        (found[i].flux > 0.0, doubts[i])
    };
    for (place, is_new) in [(new, true), (gone, false)] {
        let (up, doubts) = at(place);
        assert!(up == is_new && !doubts.any(), "{place:?}: {doubts:?}");
    }
    for (place, in_science) in hits {
        let (up, doubts) = at(place.map(|v| v as f64));
        assert!(
            up == in_science && doubts.cosmic_ray,
            "{place:?}: {doubts:?}"
        );
    }
    for (place, in_science) in holes {
        let (up, doubts) = at(place.map(|v| v as f64));
        assert!(up != in_science && doubts.hole, "{place:?}: {doubts:?}");
    }
}
