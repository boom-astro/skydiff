use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{File, create_dir_all, read_dir};
use std::io::{BufRead, BufReader, Write};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use apache_avro::types::Value;
use phot::{separation, unit_vector};
use rayon::ThreadPoolBuilder;
use rayon::prelude::*;

use crate::stacks::{Expected, Outlook, QUIET, Running, folders, store_in};
use crate::{
    Archive, Error, Grid, Job, Known, Model, Pack, Packets, Rules, Shelf, Source, Stacks, Store,
    Telescope, Topic, measure, noirlab, open, plan,
};

/// Images whose alerts are made at the same time.
const AT_ONCE: usize = 16;
/// Files copied at the same time before their images' turn. One of DECam takes minutes.
const AHEAD: usize = 6;
/// A thread that waits takes up other work, on top of its own.
pub const STACK: usize = 64 << 20;
/// What was not sent is tried again after this long.
const PAUSE: Duration = Duration::from_secs(60);
/// Images can enter the archive's list up to this many days late.
const OVERLAP: f64 = 0.5;
/// Looks after which an image that the archive does not give is left out.
const TRIES: u32 = 20;

/// Unix time in days, as MJD.
pub fn now() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    40587.0 + since.map_or(0.0, |t| t.as_secs_f64()) / 86400.0
}

/// A folder that holds a survey: what the archive has, what was measured, and the
/// alerts.
pub struct Survey {
    pub folder: PathBuf,
    pub telescope: Telescope,
    pub archive: Archive,
    /// Without it there are no scores.
    pub model: Option<Model>,
    pub rules: Rules,
    pub program: Option<i32>,
    /// Only images that the archive got since a date (MJD).
    pub since: f64,
    /// Only these, to share a survey between computers.
    pub detectors: Option<Vec<i32>>,
    /// Only images with their middle this close to a place, all in degrees.
    pub near: Option<([f64; 2], f64)>,
    /// Images measured at the same time.
    pub together: usize,
    /// The most bytes of images to keep.
    pub keep: u64,
    pub shelf: Shelf,
    /// Detections with a smaller score are not linked. A low score can still turn into
    /// an alert when other exposures have the source too.
    pub least: f64,
    pub topic: Option<Topic>,
    /// What is too faint for one image is looked for in these.
    pub stacks: Vec<Stacks>,
}

type Say<'a> = &'a (dyn Fn(String) + Sync);

/// The images that a detector took in a visit, as their names have it.
type Visit = (String, String);

#[derive(Default)]
struct Work {
    known: Vec<Known>,
    names: HashSet<String>,
    /// Those that the store will have, unless they fail.
    left: HashSet<usize>,
    /// The oldest comes first, by the hour. Then come all exposures of a visit that a
    /// detector took, as they have the same references.
    waiting: BTreeSet<(i64, Visit, i64, usize)>,
    /// To be tried again after the next look at the archive, which did not give them.
    later: Vec<usize>,
    /// The files of several detectors that were asked for before their images' turn.
    asked: HashSet<String>,
    refused: HashMap<usize, u32>,
    /// The visits with images still to be measured: how many, and when the archive had
    /// the last one (MJD).
    open: HashMap<Visit, (usize, f64)>,
    last: bool,
    /// Whether the store has all, and whether that ended early.
    ended: Option<bool>,
}

impl Work {
    fn stop(&mut self, more: &Condvar) {
        self.last = true;
        self.waiting.clear();
        more.notify_all();
    }

    fn add(&mut self, image: Known, wanted: bool) {
        if !self.names.insert(noirlab::unversioned(&image.name)) {
            return;
        }
        self.known.push(image);
        if wanted {
            self.left.insert(self.known.len() - 1);
            self.wait_for(self.known.len() - 1);
        }
    }

    fn wait_for(&mut self, i: usize) {
        let image = &self.known[i];
        let visit = visit(&image.name);
        let open = self.open.entry(visit.clone()).or_default();
        *open = (open.0 + 1, open.1.max(image.filed));
        let [hour, second] = [24.0, 86400.0].map(|n| (image.start * n) as i64);
        self.waiting.insert((hour, visit, second, i));
    }

    /// The next image whose file also has others and was not asked for yet, if its turn is
    /// near: [`Survey::tidy`] could remove it before.
    fn ask(&mut self) -> Option<String> {
        let waiting = self.waiting.iter().map(|(.., i)| &self.known[*i].name);
        let files = waiting.filter_map(|name| Some((name, noirlab::detector(name)?.0)));
        let mut first = Vec::new();
        let mut files = files.take_while(|(_, file)| {
            if !first.contains(file) {
                first.push(*file);
            }
            first.len() <= AHEAD
        });
        let (name, file) = files.find(|(_, file)| !self.asked.contains(*file))?;
        let name = name.clone();
        self.asked.insert(file.to_string());
        Some(name)
    }

    /// Notes that an image is done, and tells when the archive had the last one of its
    /// visit if no other is still to be measured.
    fn close(&mut self, visit: &Visit) -> Option<f64> {
        let (left, filed) = self.open.get_mut(visit)?;
        *left -= 1;
        let filed = (*left == 0).then_some(*filed);
        if filed.is_some() {
            self.open.remove(visit);
        }
        filed
    }

    /// For [`Stacks`] of images with these detectors.
    fn outlook(&self, telescope: Telescope) -> Outlook {
        let expected = self.left.iter().map(|i| {
            let image = &self.known[*i];
            let [x, y, z] = image.middle();
            let middle = [y.atan2(x), z.asin()].map(f64::to_degrees);
            Expected {
                band: image.band.clone(),
                cells: Grid::of(telescope, image.detector).around(middle),
                start: image.start,
            }
        });
        let recent = self.known.iter().filter(|i| i.filed > now() - QUIET);
        let filed = recent.map(|i| (i.name.clone(), i.filed));
        Outlook {
            expected: expected.collect(),
            filed: filed.collect(),
        }
    }
}

struct Done {
    visit: Visit,
    /// `None` if the image is tried again.
    image: Option<usize>,
    pack: Option<PathBuf>,
}

impl Survey {
    pub fn new(folder: impl Into<PathBuf>) -> Result<Survey, Error> {
        let folder = folder.into();
        for part in ["images", "packs", "alerts"] {
            create_dir_all(folder.join(part))?;
        }
        Ok(Survey {
            archive: Archive::new(folder.join("images")),
            folder,
            telescope: Telescope::default(),
            model: Some(Model::of(Telescope::default())?),
            rules: Rules::default(),
            program: None,
            since: now(),
            detectors: None,
            near: None,
            together: 2,
            keep: 500_000_000_000,
            shelf: Shelf::new(24),
            least: 0.02,
            topic: None,
            stacks: Vec::new(),
        })
    }

    fn catalog(&self) -> PathBuf {
        self.folder.join("catalog.jsonl")
    }

    fn pack(&self, name: &str) -> PathBuf {
        self.folder.join("packs").join(format!("{name}.pack"))
    }

    /// Why an image could not be measured, so that it is not tried again.
    fn failure(&self, name: &str) -> PathBuf {
        self.pack(name).with_extension("failed")
    }

    /// Whether an image was measured, or cannot be.
    pub fn done(&self, name: &str) -> bool {
        self.pack(name).exists() || self.failure(name).exists()
    }

    fn wants(&self, image: &Known) -> bool {
        self.program.is_none_or(|program| image.program == program)
            && image.filed >= self.since
            && self
                .detectors
                .as_ref()
                .is_none_or(|own| own.contains(&image.detector))
            && self.near.is_none_or(|(place, radius)| {
                separation(unit_vector(place), image.middle()) <= 3600.0 * radius
            })
            && !self.done(&image.name)
    }

    /// Measures the images that the archive has and, unless this is done only `once`,
    /// those that it gets, each as soon as it is there. When all of a detector's
    /// exposures of a visit are measured, links what they show and sends the alerts.
    pub fn run(&self, once: bool, say: Say) -> Result<(), Error> {
        let mut work = Work::default();
        for image in read(&self.catalog())? {
            let wanted = self.wants(&image);
            work.add(image, wanted);
        }
        let images = store_in(&self.folder);
        let mut store = Store::open(&images)?;
        let Some(model) = &self.model else {
            return Err(Error::Input("alerts need a model".into()));
        };
        let packets = Packets::new(model.threshold, &model.name)?;
        let mut packs: HashMap<Visit, Vec<PathBuf>> = HashMap::new();
        for path in self.packs()? {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            if store.image(&name)?.is_none() {
                packs.entry(visit(&name)).or_default().push(path);
            }
        }
        let whole: Vec<Visit> = packs.keys().cloned().collect();
        let whole = whole.iter().filter(|visit| !work.open.contains_key(visit));
        let whole: Vec<PathBuf> = whole.filter_map(|v| packs.remove(v)).flatten().collect();
        store.add(&whole, self.least)?;
        let mut stacks = self.running(packets.threshold)?;
        let of_images = Store::open(&images)?;
        let others = folders(&self.folder)?.into_iter().map(|f| store_in(&f));
        store.share(&others.collect::<Vec<_>>())?;
        let mut linked: HashMap<Visit, Vec<usize>> = HashMap::new();

        let (work, more) = (Mutex::new(work), Condvar::new());
        std::thread::scope(|scope| {
            let (send_done, done) = channel();
            for _ in 0..self.together.max(1) {
                let send_done = send_done.clone();
                scope.spawn(|| self.work(&work, &more, send_done, say));
            }
            drop(send_done);
            scope.spawn(|| self.look(&work, &more, once, say));
            if self.telescope == Telescope::Decam {
                for _ in 0..AHEAD {
                    scope.spawn(|| self.copy(&work, &more));
                }
            }
            let adding = scope.spawn(|| {
                let done = self.add_up(&mut stacks, of_images, &work, &more, say);
                // Nothing else would tell the others.
                if done.is_err() {
                    lock(&work).stop(&more);
                }
                done
            });
            let result = (|| {
                loop {
                    match done.recv_timeout(PAUSE) {
                        Ok(Done { visit, image, pack }) => {
                            packs.entry(visit.clone()).or_default().extend(pack);
                            linked.entry(visit.clone()).or_default().extend(image);
                            let Some(filed) = lock(&work).close(&visit) else {
                                continue;
                            };
                            let packs = packs.remove(&visit).unwrap_or_default();
                            store.add(&packs, self.least)?;
                            let linked = linked.remove(&visit).unwrap_or_default();
                            let mut left = lock(&work);
                            linked.iter().for_each(|i| _ = left.left.remove(i));
                            drop(left);
                            let sent = self.send(&mut store, &packets, say)?;
                            if !packs.is_empty() {
                                let minutes = 1440.0 * (now() - filed);
                                let (visit, left) = (visit.0, lock(&work).waiting.len());
                                say(format!(
                                    "{visit}: {sent} alerts {minutes:.1} minutes after the archive had it, {left} images left"
                                ));
                            }
                            self.tidy(self.keep)?;
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            _ = self.send(&mut store, &packets, say)?
                        }
                        Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                }
            })();
            let mut left = lock(&work);
            left.stop(&more);
            left.ended = Some(result.is_err());
            drop(left);
            let adding = adding.join().unwrap_or_else(|why| resume_unwind(why));
            result.and(adding)
        })
    }

    fn running(&self, likely: f64) -> Result<Vec<Running<'_>>, Error> {
        let mut stacks: Vec<&Stacks> = self.stacks.iter().collect();
        stacks.sort_by(|a, b| a.days.total_cmp(&b.days));
        let stacks = stacks.into_iter();
        let stacks = stacks.map(|about| Running::open(&self.folder, about, self.telescope, likely));
        stacks.collect()
    }

    /// Makes the stacks that the images in the store allow, and asks the archive for none.
    pub fn stack(&self, say: Say) -> Result<(), Error> {
        let likely = self.model.as_ref().map_or(0.0, |model| model.threshold);
        let images = Store::open(&store_in(&self.folder))?;
        let mut work = Work::default();
        for image in read(&self.catalog())? {
            work.add(image, false);
        }
        let mut stacks = self.running(likely)?;
        let outlook = || work.outlook(self.telescope);
        for i in 0..stacks.len() {
            let (shorter, others) = stacks.split_at_mut(i);
            let say = |line| say(line);
            others[0].go_on(&images, shorter, &outlook, &|| false, &say)?;
        }
        Ok(())
    }

    /// Makes the stacks whose time is over, until the store has all images.
    fn add_up(
        &self,
        stacks: &mut [Running],
        images: Store,
        work: &Mutex<Work>,
        more: &Condvar,
        say: Say,
    ) -> Result<(), Error> {
        let outlook = || lock(work).outlook(self.telescope);
        let stop = || lock(work).ended == Some(true);
        while !stacks.is_empty() {
            let last = lock(work).ended.is_some();
            for i in 0..stacks.len() {
                let (shorter, others) = stacks.split_at_mut(i);
                if !others[0].go_on(&images, shorter, &outlook, &stop, &|line| say(line))? {
                    return Ok(());
                }
            }
            if last {
                break;
            }
            let wait = more.wait_timeout_while(lock(work), PAUSE, |work| work.ended.is_none());
            drop(wait);
        }
        Ok(())
    }

    /// Sends what was not sent yet. Without an answer from the brokers it is kept for
    /// later, as they may come back.
    fn send(&self, store: &mut Store, packets: &Packets, say: Say) -> Result<usize, Error> {
        let (folder, topic) = (self.folder.join("alerts"), self.topic.as_ref());
        match send(store, packets, &folder, topic, packets.threshold) {
            Err(Error::Kafka(why)) => {
                say(format!("alerts are kept until Kafka takes them: {why}"));
                Ok(0)
            }
            sent => sent,
        }
    }

    fn look(&self, work: &Mutex<Work>, more: &Condvar, once: bool, say: Say) {
        // What a program of JWST can be compared with is mostly of others.
        let program = self.program.filter(|_| self.telescope != Telescope::Jwst);
        loop {
            let filed = |work: &Work| work.known.iter().map(|i| i.filed).fold(0.0, f64::max);
            let last = filed(&lock(work));
            let from = self.telescope.beginning().max(last - OVERLAP);
            let archive = &self.archive;
            match archive.search(self.telescope, program, &date(from)) {
                Ok(found) => {
                    match append(&self.catalog(), &found) {
                        Ok(0) => {}
                        Ok(new) => say(format!("{new} new images")),
                        Err(why) => say(format!("the catalog could not be written: {why}")),
                    }
                    let found = found.into_iter().map(|image| (self.wants(&image), image));
                    let found: Vec<(bool, Known)> = found.collect();
                    let mut work = lock(work);
                    for (wanted, image) in found {
                        work.add(image, wanted);
                    }
                }
                Err(why) => say(format!("no answer from the archive: {why}")),
            }
            let mut work = lock(work);
            for i in std::mem::take(&mut work.later) {
                work.wait_for(i);
            }
            work.last |= once;
            more.notify_all();
            let wait = |work: MutexGuard<'_, Work>| -> bool {
                let pause = self.telescope.pause();
                let ended = more.wait_timeout_while(work, pause, |work| !work.last);
                ended.map_or(true, |(work, _)| work.last)
            };
            if wait(work) {
                return;
            }
        }
    }

    /// Copies files before their images' turn. Those who measure the images try again if
    /// this fails.
    fn copy(&self, work: &Mutex<Work>, more: &Condvar) {
        loop {
            let mut next = None;
            let nothing = |work: &mut Work| {
                next = work.ask();
                next.is_none() && (!work.last || !work.waiting.is_empty())
            };
            drop(more.wait_while(lock(work), nothing));
            let Some(name) = next else {
                return;
            };
            self.archive.get(&name).ok();
        }
    }

    fn work(&self, work: &Mutex<Work>, more: &Condvar, done: Sender<Done>, say: Say) {
        loop {
            let (i, image, job) = {
                let nothing = |work: &mut Work| work.waiting.is_empty() && !work.last;
                let waited = more.wait_while(lock(work), nothing);
                let mut work = waited.unwrap_or_else(PoisonError::into_inner);
                let Some((.., i)) = work.waiting.pop_first() else {
                    return;
                };
                more.notify_all();
                let image = work.known[i].clone();
                let job = plan(&image, &work.known, &self.rules);
                (i, image, job)
            };
            let mut again = false;
            let pack = job.and_then(|job| match self.one(&image.name, &job, say) {
                Ok(pack) => Some(pack),
                Err(Error::Archive(_) | Error::Io(_)) => {
                    let mut work = lock(work);
                    let times = work.refused.entry(i).or_default();
                    *times += 1;
                    again = *times < TRIES;
                    if again {
                        work.later.push(i);
                    }
                    None
                }
                Err(_) => None,
            });
            let visit = visit(&image.name);
            let image = (!again).then_some(i);
            if done.send(Done { visit, image, pack }).is_err() {
                return;
            }
        }
    }

    /// Measures images and nothing else, so that many computers can share a folder. Gives
    /// how many were measured and how many failed.
    pub fn measure(&self, jobs: &[(String, Job)], say: Say) -> [usize; 2] {
        let queue = Mutex::new(jobs.iter());
        let next = || queue.lock().unwrap_or_else(PoisonError::into_inner).next();
        let work = || {
            let mut done = [0; 2];
            while let Some((name, job)) = next() {
                done[usize::from(self.one(name, job, say).is_err())] += 1;
            }
            done
        };
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..self.together.max(1))
                .map(|_| scope.spawn(work))
                .collect();
            let done = threads.into_iter().filter_map(|thread| thread.join().ok());
            done.fold([0; 2], |a, b| [a[0] + b[0], a[1] + b[1]])
        })
    }

    fn one(&self, name: &str, job: &Job, say: Say) -> Result<PathBuf, Error> {
        let path = self.pack(name);
        let all = rayon::current_num_threads();
        let share = (2 * all).div_ceil(self.together.max(1)).min(all);
        let work = || {
            // One more, as the one that asks for images waits for them.
            let pool = ThreadPoolBuilder::new()
                .num_threads(share + 1)
                .stack_size(STACK);
            let pool = pool.build().map_err(std::io::Error::other)?;
            let get = |file: &str, crowded| {
                let read = || {
                    let file = self.archive.get(file)?;
                    pool.install(|| open(&file, crowded))
                };
                self.shelf.get(file, crowded, read)
            };
            let pack = pool.install(|| measure(job, self.model.as_ref(), &get, &|_| {}))?;
            pack.write(&path).map(|()| pack.header)
        };
        // A panic in one image must not stop the survey.
        let done = catch_unwind(AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err(Error::Input("the program panicked".into())));
        match done {
            Ok(header) => {
                say(header.to_string());
                Ok(path)
            }
            Err(why) => {
                say(format!("{name} failed: {why}"));
                // The archive may answer later.
                if !matches!(why, Error::Archive(_) | Error::Io(_)) {
                    std::fs::write(self.failure(name), why.to_string()).ok();
                }
                Err(why)
            }
        }
    }

    fn packs(&self) -> Result<Vec<PathBuf>, Error> {
        let files = read_dir(self.folder.join("packs"))?;
        let mut packs = files
            .map(|file| Ok(file?.path()))
            .collect::<Result<Vec<PathBuf>, Error>>()?;
        packs.retain(|path| path.extension().is_some_and(|end| end == "pack"));
        Ok(packs)
    }

    /// Removes the images used longest ago until the others take up at most this many
    /// bytes. The archive still has them.
    pub fn tidy(&self, most: u64) -> Result<(), Error> {
        let mut files = Vec::new();
        for file in read_dir(&self.archive.images)? {
            let file = file?;
            let name = file.file_name().to_string_lossy().into_owned();
            let telescope = Telescope::of(&name);
            // No archive gives those of ZTF again. The masks of DECam go with their images.
            let is_mask = telescope == Telescope::Decam && !name.contains("_ooi_");
            if telescope == Telescope::Ztf || is_mask || !name.ends_with(telescope.ending()) {
                continue;
            }
            // Others can use the folder, and have removed it.
            if let Ok(about) = file.metadata() {
                files.push((about.modified()?, about.len(), file.path()));
            }
        }
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        let mut sum = 0;
        for (_, size, path) in files {
            sum += size;
            if sum > most {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if Telescope::of(&name) == Telescope::Decam {
                    std::fs::remove_file(path.with_file_name(noirlab::mask(&name))).ok();
                }
                std::fs::remove_file(path).ok();
            }
        }
        Ok(())
    }
}

fn lock(work: &Mutex<Work>) -> MutexGuard<'_, Work> {
    work.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The part of an image's name that its visit, detector and filter share with it. Names of
/// JWST do not tell the filter.
fn visit(name: &str) -> Visit {
    let (visit, rest) = name.split_once('_').unwrap_or((name, ""));
    let rest = match Telescope::of(name) {
        Telescope::Roman => rest.split_once('_'),
        Telescope::Jwst => rest.rsplit_once('_'),
        // Each exposure is a visit of its own.
        Telescope::Ztf | Telescope::Decam => return (name.into(), String::new()),
    };
    (visit.into(), rest.map_or("", |(_, rest)| rest).into())
}

/// Sends alerts for the detections that none was sent for, to a topic if there is one,
/// and writes a file of them for each image. Gives their number.
pub fn send(
    store: &mut Store,
    packets: &Packets,
    folder: &Path,
    topic: Option<&Topic>,
    threshold: f64,
) -> Result<usize, Error> {
    let write = |image: &str, sources: &[Source], alerts: Vec<Value>| {
        if let Some(topic) = topic {
            let all = sources.par_iter().zip(&alerts);
            let messages = all.map(|(s, alert)| Ok((s.object, packets.message(alert.clone())?)));
            topic.send(&messages.collect::<Result<Vec<_>, Error>>()?)?;
        }
        // More may follow when later exposures confirm others of its detections.
        let mut path = folder.join(format!("{image}.avro"));
        let mut more = 1;
        while path.exists() {
            more += 1;
            path = folder.join(format!("{image}.{more}.avro"));
        }
        packets.write(&path, alerts)
    };
    send_with(store, packets, threshold, write)
}

/// Writes each alert as a message in a file of its own, in a folder for each day (UTC),
/// as brokers read them that take a file for a message.
pub fn send_each(
    store: &mut Store,
    packets: &Packets,
    folder: &Path,
    threshold: f64,
) -> Result<usize, Error> {
    let write = |_: &str, sources: &[Source], alerts: Vec<Value>| {
        let all = sources.par_iter().zip(alerts);
        all.try_for_each(|(source, alert)| {
            let folder = folder.join(date(source.mjd)[..10].replace('-', ""));
            create_dir_all(&folder)?;
            let path = folder.join(format!("{}.avro", source.id));
            Ok(std::fs::write(path, packets.message(alert)?)?)
        })
    };
    send_with(store, packets, threshold, write)
}

/// Makes the alerts of each image, and calls `write` with its name, detections and
/// alerts.
fn send_with(
    store: &mut Store,
    packets: &Packets,
    threshold: f64,
    write: impl Fn(&str, &[Source], Vec<Value>) -> Result<(), Error>,
) -> Result<usize, Error> {
    let when = now();
    let waiting = store.unsent(threshold)?;
    let images: Vec<&[Source]> = waiting.chunk_by(|a, b| a.image.id == b.image.id).collect();
    for some in images.chunks(AT_ONCE) {
        let shown = some.par_iter().map(|of_image| {
            let candidates: Vec<usize> = of_image.iter().map(|s| s.candidate).collect();
            Pack::shown(&of_image[0].image.pack, &candidates)
        });
        let shown = shown.collect::<Result<Vec<_>, _>>()?;
        for (of_image, shown) in some.iter().zip(&shown) {
            let histories = of_image.iter().map(|s| store.history(s.object));
            let histories = histories.collect::<Result<Vec<_>, _>>()?;
            let alerts = of_image
                .par_iter()
                .zip(&histories)
                .map(|(s, history)| packets.alert(s, history, shown, when))
                .collect::<Result<Vec<_>, _>>()?;
            write(&of_image[0].image.name, of_image, alerts)?;
            let ids: Vec<i64> = of_image.iter().map(|s| s.id).collect();
            store.sent(&ids, when)?;
        }
    }
    Ok(waiting.len())
}

/// A catalog has one image in each line.
pub fn read(path: &Path) -> Result<Vec<Known>, Error> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let lines = BufReader::new(File::open(path)?).lines();
    lines
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect()
}

/// Adds images to a catalog and gives how many it did not have.
pub fn append(path: &Path, found: &[Known]) -> Result<usize, Error> {
    let known = read(path)?;
    let known = known.iter().map(|image| noirlab::unversioned(&image.name));
    let mut names: HashSet<String> = known.collect();
    let mut file = File::options().create(true).append(true).open(path)?;
    let mut new = 0;
    for image in found {
        if names.insert(noirlab::unversioned(&image.name)) {
            file.write_all(format!("{}\n", serde_json::to_string(image)?).as_bytes())?;
            new += 1;
        }
    }
    Ok(new)
}

/// A date (MJD) as the archive writes it.
pub fn date(mjd: f64) -> String {
    let seconds = (mjd * 86400.0).floor() as i64;
    let (days, left) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    // Days from 1 March of the year 0, so that leap days end a year.
    let days = days + 678_881;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let of_year = day - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let of_month = of_year - (153 * month + 2) / 5 + 1;
    let (month, next) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    let year = year + era * 400 + next;
    let [h, m, s] = [left / 3600, left / 60 % 60, left % 60];
    format!("{year:04}-{month:02}-{of_month:02}T{h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use phot::parse_mjd;

    use super::*;

    #[test]
    fn a_date_is_written_as_it_is_read() {
        for text in [
            "2026-12-28T03:04:05",
            "2028-02-29T23:59:59",
            "2027-01-01T00:00:00",
        ] {
            let mjd = parse_mjd(text).unwrap();
            assert_eq!(date(mjd + 1e-6), text);
        }
    }

    #[test]
    fn a_visit_has_all_exposures_of_a_detector() {
        let first = visit("jw01727053001_02101_00001_nrcb4");
        assert_eq!(first, ("jw01727053001".into(), "nrcb4".into()));
        assert_eq!(visit("jw01727053001_04101_00002_nrcb4"), first);
        assert_ne!(visit("jw01727053001_02101_00001_nrcb3"), first);
        let roman = visit("r0140001063001001014_0002_wfi07_f146");
        assert_eq!(roman, ("r0140001063001001014".into(), "wfi07_f146".into()));
    }

    #[test]
    fn a_file_with_many_detectors_is_asked_for_once() {
        let mut work = Work::default();
        for (exposure, start) in [
            ("c4d_261230_070529_ooi_g_dsl", 100.1),
            ("c4d_261230_043118_ooi_r_dsl", 100.0),
        ] {
            for detector in [1, 2] {
                let image = Known {
                    name: format!("{exposure}_ccd{detector:02}"),
                    program: 589_422,
                    detector,
                    band: "g".into(),
                    start,
                    filed: start,
                    exposure_time: None,
                    corners: Vec::new(),
                };
                work.add(image, true);
            }
        }
        let again = Known {
            name: "c4d_261230_043118_ooi_r_v1_ccd01".into(),
            ..work.known[0].clone()
        };
        work.add(again, true);
        assert_eq!(work.known.len(), 4);
        assert_eq!(work.ask().unwrap(), "c4d_261230_043118_ooi_r_dsl_ccd01");
        assert_eq!(work.ask().unwrap(), "c4d_261230_070529_ooi_g_dsl_ccd01");
        assert_eq!(work.ask(), None);
    }

    #[test]
    fn a_visit_waits_for_its_exposures() {
        let image = |name: &str, start: f64| Known {
            name: name.into(),
            program: 1400,
            detector: 7,
            band: "F146".into(),
            start,
            filed: start + 0.1,
            exposure_time: None,
            corners: Vec::new(),
        };
        let first = image("r0140001063001001014_0001_wfi07_f146", 100.0);
        let second = image("r0140001063001001014_0002_wfi07_f146", 100.01);
        let other = image("r0140001063001001014_0001_wfi08_f146", 99.0);
        let mut work = Work::default();
        for image in [&second, &first, &first, &other] {
            work.add(image.clone(), true);
        }
        let order: Vec<&str> = work
            .waiting
            .iter()
            .map(|(.., i)| work.known[*i].name.as_str())
            .collect();
        assert_eq!(order, [&other.name, &first.name, &second.name]);
        assert_eq!(work.close(&visit(&first.name)), None);
        assert_eq!(work.close(&visit(&other.name)), Some(other.filed));
        assert_eq!(work.close(&visit(&second.name)), Some(second.filed));
        assert!(work.open.is_empty());
    }
}
