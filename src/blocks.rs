//! Convolutions of large images with short filters, one block of the image at a
//! time (overlap-save), so that no transform is larger than a block.

use std::ops::Mul;

use ndarray::{Array2, ArrayView2, ArrayViewMut2, Axis, s};
use rayon::prelude::*;
use rustfft::num_complex::Complex64;

use crate::Pixel;
use crate::fourier::{Fft2, Spectrum, Work, even_fast_size};

/// Beyond this many pixels a block and its transform leave a core's cache.
const CACHED: usize = 640 * 640;
/// The extra cost of a transform that does.
const UNCACHED_COST: f64 = 1.3;
/// Threads that the blocks are chosen for. The true number would change their size,
/// and with it the rounding of the result.
const THREADS: usize = 8;

pub(crate) struct Blocks {
    shape: [usize; 2],
    pub fft: Fft2,
    /// The pixels of the result that one block gives.
    step: [usize; 2],
    /// The pixels of a block before those.
    lead: usize,
}

impl Blocks {
    /// For filters that reach `reach` pixels from their centre, on images that
    /// count as zero beyond their edges.
    pub fn new(shape: [usize; 2], reach: usize) -> Self {
        let radix_penalty = |n: usize| {
            if n.is_power_of_two() {
                1.0
            } else if !n.is_multiple_of(5) {
                1.08
            } else {
                1.18
            }
        };
        let cost = |grid: [usize; 2], blocks: usize| {
            let pixels = grid[0] * grid[1];
            let slow = if pixels > CACHED { UNCACHED_COST } else { 1.0 };
            let radix = radix_penalty(grid[0]) * radix_penalty(grid[1]);
            blocks.div_ceil(THREADS) as f64 * pixels as f64 * (pixels as f64).log2() * slow * radix
        };
        let whole = shape.map(|n| even_fast_size(n + reach));
        let mut best = (cost(whole, 1), whole, shape, 0);
        let mut side = even_fast_size(4 * reach + 32);
        while side < whole[0].max(whole[1]) {
            let step = side - 2 * reach;
            let blocks = shape[0].div_ceil(step) * shape[1].div_ceil(step);
            let cost = cost([side; 2], blocks);
            if cost < best.0 {
                best = (cost, [side; 2], [step; 2], reach);
            }
            side = even_fast_size(side + 1);
        }
        let (_, grid, step, lead) = best;
        Blocks {
            shape,
            fft: Fft2::new(grid),
            step,
            lead,
        }
    }

    /// One block that holds the image and `pad` more pixels.
    pub fn whole(shape: [usize; 2], pad: usize) -> Self {
        Blocks {
            shape,
            fft: Fft2::new(shape.map(|n| even_fast_size(n + pad))),
            step: shape,
            lead: 0,
        }
    }

    /// Blocks that each give about `step` pixels a side of the result, for filters
    /// that differ from block to block.
    pub fn tiles(shape: [usize; 2], reach: usize, step: usize) -> Self {
        let fft = Fft2::new(shape.map(|n| even_fast_size(n.min(step) + 2 * reach)));
        Blocks {
            shape,
            step: [fft.n0, fft.n1].map(|n| n - 2 * reach),
            lead: reach,
            fft,
        }
    }

    /// For images that wrap around at their edges.
    pub fn periodic(shape: [usize; 2]) -> Self {
        Blocks {
            shape,
            fft: Fft2::new(shape),
            step: shape,
            lead: 0,
        }
    }

    pub fn is_periodic(&self) -> bool {
        [self.fft.n0, self.fft.n1] == self.shape
    }

    pub fn lead(&self) -> usize {
        self.lead
    }

    /// The sum of the images, each convolved with the filter whose transform on
    /// the grid of `fft` comes with it.
    pub fn convolve<P, Q, T>(&self, parts: &[(ArrayView2<P>, &[T])]) -> Array2<Q>
    where
        P: Pixel,
        Q: Pixel,
        T: Copy + Sync,
        Complex64: Mul<T, Output = Complex64>,
    {
        if self.step == self.shape && rayon::current_num_threads() > 1 {
            return self.convolve_at_once(parts);
        }
        let mut out = Array2::from_elem((self.shape[0], self.shape[1]), Q::from_value(0.0));
        if parts.len() == 1 {
            let (image, filter) = parts[0];
            self.cut(&mut out).into_par_iter().for_each_init(
                || (self.fft.work(), Vec::new()),
                |(work, spec), (start, mut out)| {
                    let (out_ny, out_nx) = out.dim();
                    let ((rows, top), (columns, left)) = self.block_ranges(start);
                    let sub = image.slice_move(s![rows, columns]);
                    if sub.iter().all(|v| v.value() == 0.0) {
                        return;
                    }
                    let first = self.lead;
                    self.fft.convolve_rows_range(
                        spec,
                        filter,
                        work,
                        top..top + sub.nrows(),
                        first..first + out_ny,
                        |y, row| {
                            let sy = y - top;
                            row[..left].fill(0.0);
                            row[left + sub.ncols()..].fill(0.0);
                            row[left..]
                                .iter_mut()
                                .zip(sub.row(sy))
                                .for_each(|(r, v)| *r = v.value());
                            true
                        },
                        |y, row| {
                            out.row_mut(y - first)
                                .iter_mut()
                                .zip(&row[first..first + out_nx])
                                .for_each(|(o, v)| *o = Q::from_value(*v));
                        },
                    );
                },
            );
            return out;
        }
        self.cut(&mut out).into_par_iter().for_each_init(
            || (self.fft.work(), Vec::new(), Vec::new()),
            |(work, sum, part), (start, mut out)| {
                let mut empty = true;
                for (image, filter) in parts {
                    if empty {
                        if self.block(*image, start, sum, work) {
                            sum.iter_mut().zip(*filter).for_each(|(s, f)| *s = *s * *f);
                            empty = false;
                        }
                    } else if self.block(*image, start, part, work) {
                        let products = part.iter().zip(*filter).map(|(v, f)| *v * *f);
                        sum.iter_mut().zip(products).for_each(|(s, v)| *s += v);
                    }
                }
                if empty {
                    return;
                }
                self.rows(sum, work, out.dim(), 0, |y, row| {
                    out.row_mut(y)
                        .iter_mut()
                        .zip(row)
                        .for_each(|(o, v)| *o = Q::from_value(*v));
                });
            },
        );
        out
    }

    /// [`convolve`](Self::convolve) for a single block, its transforms shared
    /// among the threads.
    fn convolve_at_once<P, Q, T>(&self, parts: &[(ArrayView2<P>, &[T])]) -> Array2<Q>
    where
        P: Pixel,
        Q: Pixel,
        T: Copy + Sync,
        Complex64: Mul<T, Output = Complex64>,
    {
        let mut sum: Spectrum = Vec::new();
        for (image, filter) in parts {
            let mut part = self.fft.image(*image);
            part.par_iter_mut()
                .zip(*filter)
                .for_each(|(v, f)| *v = *v * *f);
            if sum.is_empty() {
                sum = part;
            } else {
                sum.par_iter_mut().zip(&part).for_each(|(s, v)| *s += v);
            }
        }
        let image = self.fft.image_of(&sum);
        image
            .slice(s![..self.shape[0], ..self.shape[1]])
            .mapv(Q::from_value)
    }

    /// An image cut into the parts that the blocks give, each with its first pixel.
    pub fn cut<'a, Q>(&self, image: &'a mut Array2<Q>) -> Vec<([usize; 2], ArrayViewMut2<'a, Q>)> {
        let mut parts = Vec::new();
        for (i, mut band) in image
            .axis_chunks_iter_mut(Axis(0), self.step[0])
            .enumerate()
        {
            let mut start = 0;
            while !band.is_empty() {
                let width = self.step[1].min(band.ncols());
                let (part, rest) = band.split_at(Axis(1), width);
                parts.push(([i * self.step[0], start], part));
                band = rest;
                start += width;
            }
        }
        parts
    }

    /// The first pixel and the shape of the part of the image that each block gives.
    pub fn parts(&self) -> Vec<([usize; 2], (usize, usize))> {
        let along = |axis: usize| (0..self.shape[axis]).step_by(self.step[axis]);
        let size = |start: usize, axis: usize| self.step[axis].min(self.shape[axis] - start);
        along(0)
            .flat_map(|y| along(1).map(move |x| ([y, x], (size(y, 0), size(x, 1)))))
            .collect()
    }

    /// The number, in the order of [`cut`](Self::cut), of the part that holds a
    /// pixel.
    pub fn part_of(&self, [y, x]: [usize; 2]) -> usize {
        y / self.step[0] * self.shape[1].div_ceil(self.step[1]) + x / self.step[1]
    }

    /// Transforms a block back and hands over the rows of its part of the image,
    /// which has this shape, with `margin` more pixels on each side.
    pub fn rows(
        &self,
        spectrum: &mut Spectrum,
        work: &mut Work,
        (ny, nx): (usize, usize),
        margin: usize,
        mut take: impl FnMut(usize, &[f64]),
    ) {
        let first = self.lead - margin;
        let out_rows = first..first + ny + 2 * margin;
        self.fft
            .inverse_rows_range(spectrum, work, out_rows, |y, row| {
                take(y - first, &row[first..first + nx + 2 * margin]);
            });
    }

    fn block_ranges(
        &self,
        start: [usize; 2],
    ) -> (
        (std::ops::Range<usize>, usize),
        (std::ops::Range<usize>, usize),
    ) {
        let range = |axis: usize| {
            let first = start[axis].saturating_sub(self.lead);
            let last =
                (start[axis] + [self.fft.n0, self.fft.n1][axis] - self.lead).min(self.shape[axis]);
            (first..last, first + self.lead - start[axis])
        };
        (range(0), range(1))
    }

    /// Transforms the block around the pixels from `start` on; false when the
    /// image is zero there.
    pub fn block<P: Pixel>(
        &self,
        image: ArrayView2<P>,
        start: [usize; 2],
        spectrum: &mut Vec<Complex64>,
        work: &mut Work,
    ) -> bool {
        let ((rows, top), (columns, left)) = self.block_ranges(start);
        let image = image.slice_move(s![rows, columns]);
        if image.iter().all(|v| v.value() == 0.0) {
            return false;
        }
        self.fft
            .forward_rows_range(spectrum, work, top..top + image.nrows(), |y, row| {
                let sy = y - top;
                row[..left].fill(0.0);
                row[left + image.ncols()..].fill(0.0);
                row[left..]
                    .iter_mut()
                    .zip(image.row(sy))
                    .for_each(|(r, v)| *r = v.value());
                true
            });
        true
    }
}
