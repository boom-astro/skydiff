//! Alerts for what changed on the sky, from new images as they become public.
//!
//! [`Subtraction`] makes the sky between the pixels from earlier images and takes it from
//! a new one; [`find`] measures what stands out, a [`Model`] tells how likely each of
//! those is to be real, and a [`Pack`] keeps enough to measure any other place later. A
//! [`Store`] links detections to objects, [`Packets`] writes alerts, and a [`Survey`]
//! does all of it for the images that an archive gets.

#![recursion_limit = "256"]

mod archive;
mod beside;
mod blend;
mod coadd;
mod drift;
mod error;
mod fakes;
mod find;
mod fits;
mod ground;
mod healpix;
mod kafka;
mod leftover;
mod look;
mod measure;
mod name;
mod neighbors;
mod network;
mod noirlab;
mod pack;
mod packet;
mod plan;
mod plate;
mod points;
mod polish;
mod sample;
mod scene;
mod score;
mod shape;
mod shelf;
mod stacks;
mod store;
mod subtract;
mod telescope;
mod watch;
mod zero;
mod ztf;

pub use archive::Archive;
pub use beside::{Beside, Fixed};
pub use coadd::{Cell, Grid, Span, Stacked, stack};
pub use drift::{Drift, Drifter, cells, drift, together};
pub use error::Error;
pub use fakes::{Fake, choose, vary};
pub use find::{Candidate, FEATURES, find};
pub use kafka::Topic;
pub use look::Look;
pub use measure::{Job, examine, measure, open};
pub use name::Name;
pub use neighbors::Neighbor;
pub use network::Network;
pub use noirlab::proposal;
pub use pack::{Cutouts, Forced, Header, Maps, Pack, Packed, Reference};
pub use packet::Packets;
pub use plan::{Known, Rules, plan};
pub use plate::Plate;
pub use score::Model;
pub use shape::{Fitted, Shape};
pub use shelf::Shelf;
pub use stacks::{FEW, RULE, Stacks, THRESHOLD, stack_of};
pub use store::{Area, History, Object, Point, Source, Store, Stored};
pub use subtract::{Placed, Quality, Subtracted, Subtraction, Unused};
pub use telescope::Telescope;
pub use watch::{STACK, Survey, append, date, now, read, send, send_each};
pub use zero::Boom;
