//! `skydiff-alerts`: see the README.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use alerts::{
    Archive, Area, Boom, Cell, Drift, Error, FEW, Job, Known, Model, Pack, Packed, Packets, RULE,
    Rules, STACK, Shelf, Stacks, Store, Stored, Survey, Telescope, Topic, append, cells, choose,
    drift, measure, open, plan, proposal, read, send, send_each, stack_of, together, vary,
};
use phot::parse_mjd;
use rayon::prelude::*;

const USAGE: &str = "usage:
  skydiff-alerts watch PROGRAM FOLDER [--telescope NAME] [--since DATE] [--kafka FILE]
              [--topic NAME] [--stacks DAYS,...] [--detectors 1,2,...] [--near RA,DEC,RADIUS]
              [--together N] [--keep GB] [--boom URL] [--once]
                                              makes alerts for the images of a program, or
                                              of `all`, that the archive gets from a date
                                              on, and sends them to a Kafka topic with the
                                              settings of a client properties file. Images
                                              of some days together make alerts too, for a
                                              topic of each length. The telescope is roman,
                                              jwst, ztf or decam, whose programs are
                                              proposals such as 2025B-589422. Images of
                                              DECam get their zero points from the stars of
                                              Gaia, from the API of a BOOM if one is named
                                              here or in SKYDIFF_BOOM, with the login in
                                              SKYDIFF_BOOM_USER and SKYDIFF_BOOM_PASSWORD,
                                              or from public servers
or, one step at a time:
  skydiff-alerts search PROGRAM SINCE CATALOG [--telescope NAME] [--images DIR]
                                              adds the images that the archive, or for ZTF
                                              the folder, got since a date to a catalog
  skydiff-alerts plan CATALOG SINCE JOBS [--apart HOURS]
                                              writes a job for each image filed since a
                                              date (MJD) that has earlier ones, or any
                                              taken this long before or after it
  skydiff-alerts measure JOB PACK [--images DIR] [--model FILE] [--boom URL]
                                              subtracts, and measures what changed
  skydiff-alerts batch FOLDER JOBS [--images DIR] [--together N] [--keep GB] [--model FILE]
              [--boom URL]
                                              measures those of a list of jobs that the
                                              packs of a folder do not have yet
  skydiff-alerts score [--model FILE] PACK...    scores the candidates again
  skydiff-alerts repack PACK...                  writes packs of the old format in the new one
  skydiff-alerts link STORE PACK...              links what changed to objects
  skydiff-alerts follow STORE EARLIER            gives objects the numbers they have in the
                                              store of an earlier run
  skydiff-alerts alerts STORE FOLDER [--each] [--stacks] [--telescope NAME]
              [--kafka FILE] [--topic NAME]
                                              writes, and sends, alerts for what is likely
                                              to be real: a file for each image, or for
                                              each alert, in a folder for each day, as BOOM
                                              reads them
to find what is too faint for one image:
  skydiff-alerts stack STORE FOLDER DAYS [--end MJD] [--within W,E,S,N] [--least N]
                                              adds up the differences of the images of a
                                              store over the days before a time, for each
                                              band and 0.1 degree of the sky (0.9 for ZTF,
                                              0.24 for DECam)
                                              with enough images, and measures what stands
                                              out in packs that can be linked in a store of
                                              their own. What alerts of its images show gets
                                              no score
  skydiff-alerts drift STORE [--hours N] [--within W,E,S,N] [--since MJD] [--end MJD]
              [--least N] [--threshold N] [--slowest N] [--backward]
                                              adds up the differences of at least 3 exposures
                                              within 12 hours, in all bands together, along
                                              the paths of objects beyond Neptune, and prints
                                              a line of JSON for each that stands out by 7
                                              times the noise, with its speed. Backward, all
                                              that it finds is false
to link a large part of the sky on many computers:
  skydiff-alerts images STORE [--part N] PACK... adds images, but not what changed in them
  skydiff-alerts link STORE --part N --within W,E,S,N
                                              links what changed between two right
                                              ascensions and two declinations. Give each
                                              copy of the store an area and a number of its
                                              own, so that their alerts can be used together
and to look at the results:
  skydiff-alerts show PACK                       prints what was measured as JSON
  skydiff-alerts flux PACK [RA DEC]              the flux and its error in nJy at a place, or
                                              at those on the lines of the input
  skydiff-alerts maps PACK FITS                  writes the flux that a source would have at
                                              each pixel, and its error, as images
  skydiff-alerts moving STORE                    detections that move slowly, such as objects
                                              beyond Neptune, as CSV
  skydiff-alerts model [--telescope NAME]        the name of the model that gives the scores
  skydiff-alerts features                        what the model gives the scores from
  skydiff-alerts fakes IMAGE COUNT FAINT BRIGHT  prints sources to add to jobs for a test,
                                              with fluxes between two values in nJy
  skydiff-alerts fakes IMAGE COUNT --stars       prints changes of its stars instead";

/// Candidates with a smaller score are not linked.
const LEAST: f64 = 0.02;
/// Images measured before those that take too much space are removed.
const AT_ONCE: usize = 54;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let threads = rayon::ThreadPoolBuilder::new().stack_size(STACK);
    threads.build_global().expect("no thread runs yet");
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("skydiff-alerts: {why}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[&str]) -> Result<(), Error> {
    let start = Instant::now();
    let say = |line: String| eprintln!("{:6.1} s  {line}", start.elapsed().as_secs_f64());
    match arguments {
        ["search", program, since, catalog, options @ ..] => {
            let options = Options::read(options, &["--telescope", "--images"], &[])?;
            let archive = Archive::new(options.get("--images").unwrap_or("images"));
            let telescope = options.telescope()?;
            let found = archive.search(telescope, one_program(program, telescope)?, since)?;
            let new = append(Path::new(catalog), &found)?;
            say(format!("{new} new images"));
        }
        ["plan", catalog, since, jobs, options @ ..] => {
            let options = Options::read(options, &["--apart"], &[])?;
            let mut rules = Rules::default();
            if let Some(hours) = options.get("--apart") {
                (rules.gap, rules.later) = (number(hours)? / 24.0, true);
            }
            let known = read(Path::new(catalog))?;
            let since = number(since)?;
            std::fs::create_dir_all(jobs)?;
            let new: Vec<&Known> = known.iter().filter(|image| image.filed >= since).collect();
            let write = |image: &&Known| {
                let Some(job) = plan(image, &known, &rules) else {
                    return Ok(0);
                };
                let path = Path::new(jobs).join(format!("{}.json", image.name));
                std::fs::write(path, serde_json::to_vec(&job)?)?;
                Ok::<usize, Error>(1)
            };
            let written = new
                .par_iter()
                .map(write)
                .try_reduce(|| 0, |a, b| Ok(a + b))?;
            say(format!(
                "{written} of {} images have others to compare with",
                new.len()
            ));
        }
        ["watch", program, folder, options @ ..] => {
            watch(program, folder, options, &say)?;
        }
        ["score", packs @ ..] => {
            let (model, packs) = match packs {
                ["--model", path, packs @ ..] => (Model::open(Path::new(path))?, packs),
                _ => (
                    Model::of(telescope(packs.first().map_or("", |pack| *pack)))?,
                    packs,
                ),
            };
            for path in packs.iter().map(Path::new) {
                let pack = Packed::open(path)?;
                let mut header = pack.header()?;
                let (noise, marked) = (header.noise, header.rays_marked);
                let all = header.candidates.par_iter_mut().enumerate();
                all.try_for_each(|(i, one)| {
                    one.score = Some(match &one.span {
                        Some(span) if span.known >= model.threshold => 0.0,
                        Some(span) => span.score(one.flux, one.error),
                        None => model.score(one, &pack.cutouts(i)?, noise, marked),
                    });
                    Ok::<(), Error>(())
                })?;
                pack.rewrite(path, &header)?;
            }
        }
        ["repack", packs @ ..] => {
            let repack = |path: &&str| Pack::repack(Path::new(path)).map(usize::from);
            let old = packs.par_iter().map(repack);
            let old = old.try_reduce(|| 0, |a, b| Ok(a + b))?;
            say(format!("{old} of {} packs were old", packs.len()));
        }
        [command @ ("images" | "link"), store, rest @ ..] => {
            let mut store = Store::open(Path::new(store))?;
            let options = rest.chunks(2).take_while(|v| v[0].starts_with("--"));
            let (options, packs) = rest.split_at((2 * options.count()).min(rest.len()));
            let options = Options::read(options, &["--part", "--within"], &[])?;
            if let Some(part) = options.get("--part") {
                store.part(number(part)? as u16)?;
            }
            let packs: Vec<PathBuf> = packs.iter().map(PathBuf::from).collect();
            if *command == "images" {
                say(format!("{} images", store.register(&packs)?));
                return Ok(());
            }
            let new = match options.get("--within") {
                Some(area) => {
                    store.register(&packs)?;
                    let threshold = store.threshold()?;
                    store.link(&within(area)?, LEAST, threshold)?
                }
                None => store.add(&packs, LEAST)?.len(),
            };
            say(format!("{new} detections"));
        }
        ["stack", store, folder, days, options @ ..] => {
            let options = Options::read(options, &["--end", "--within", "--least"], &[])?;
            stack_all(
                Path::new(store),
                Path::new(folder),
                number(days)?,
                &options,
                &say,
            )?;
        }
        ["drift", store, options @ ..] => {
            let values = [
                "--hours",
                "--within",
                "--since",
                "--end",
                "--least",
                "--threshold",
                "--slowest",
            ];
            let options = Options::read(options, &values, &["--backward"])?;
            drift_all(Path::new(store), &options, &say)?;
        }
        ["follow", store, earlier] => {
            if !Path::new(earlier).exists() {
                return Err(Error::Input(format!("no store {earlier}")));
            }
            let earlier = Store::open(Path::new(earlier))?;
            let kept = Store::open(Path::new(store))?.follow(&earlier)?;
            say(format!("{kept} objects keep their numbers"));
        }
        ["alerts", store, folder, options @ ..] => {
            let switches = ["--each", "--stacks"];
            let options =
                Options::read(options, &["--kafka", "--topic", "--telescope"], &switches)?;
            let topic = topic(&options)?;
            let mut store = Store::open(Path::new(store))?;
            let (model, threshold) = (Model::of(store.telescope()?)?, store.threshold()?);
            let packets = match options.get("--stacks") {
                Some(_) => Packets::stacked(threshold, RULE)?,
                None => Packets::new(threshold, &model.name)?,
            };
            std::fs::create_dir_all(folder)?;
            let folder = Path::new(folder);
            let sent = match options.get("--each") {
                Some(_) => send_each(&mut store, &packets, folder, threshold)?,
                None => send(&mut store, &packets, folder, topic.as_ref(), threshold)?,
            };
            say(format!("{sent} alerts"));
        }
        ["measure", job, pack, options @ ..] => {
            let job: Job = serde_json::from_slice(&std::fs::read(job)?)?;
            let options = Options::read(options, &["--images", "--model", "--boom"], &[])?;
            let mut archive = Archive::new(options.get("--images").unwrap_or("images"));
            archive.boom = options.boom()?;
            let model = options.model(telescope(&job.science))?;
            let get = |file: &str, crowded| {
                let path = PathBuf::from(file);
                let path = if path.exists() {
                    path
                } else {
                    archive.get(file)?
                };
                Ok(Arc::new(open(&path, crowded)?))
            };
            let result = measure(&job, model.as_ref(), &get, &say)?;
            result.write(Path::new(pack))?;
            say(result.header.to_string());
        }
        ["batch", folder, jobs, options @ ..] => {
            let options = Options::read(
                options,
                &["--images", "--together", "--keep", "--model", "--boom"],
                &[],
            )?;
            batch(folder, Path::new(jobs), &options, &say)?;
        }
        ["moving", store] => {
            let store = Store::open(Path::new(store))?;
            println!("mjd,ra,dec,band,flux,error,score,arcsec_per_hour,angle,image");
            for s in store.moving(store.threshold()?)? {
                // From degrees per day; the angle is from north through east.
                let [north, east] = s.motion.unwrap_or_default().map(|v| v * 150.0);
                let angle = east.atan2(north).to_degrees().rem_euclid(360.0);
                let ([ra, dec], rate) = (s.sky, north.hypot(east));
                println!(
                    "{:.5},{ra:.6},{dec:.6},{},{:.0},{:.0},{:.2},{rate:.2},{angle:.0},{}",
                    s.image.mjd, s.image.band, s.flux, s.error, s.total, s.image.name
                );
            }
        }
        ["model", options @ ..] => {
            let options = Options::read(options, &["--telescope"], &[])?;
            let model = Model::of(options.telescope()?)?;
            println!("{}, alerts from {}", model.name, model.threshold);
        }
        ["features"] => println!("{}", alerts::FEATURES.join("\n")),
        ["show", pack] => println!(
            "{}",
            serde_json::to_string(&Packed::open(Path::new(pack))?.header()?)?
        ),
        ["maps", pack, fits] => Packed::open(Path::new(pack))?.write_fits(Path::new(fits))?,
        ["flux", pack, position @ ..] => {
            let pack = Packed::open(Path::new(pack))?;
            let print = |position: &[&str]| {
                let [ra, dec] = position else {
                    return Err(Error::Input(format!("{position:?} is not a position")));
                };
                match pack.fluxes(&[[number(ra)?, number(dec)?]])?[..] {
                    [Some(forced)] => println!("{:.1} {:.1}", forced.flux, forced.error),
                    _ => println!("nan nan"),
                }
                Ok(())
            };
            if position.is_empty() {
                for line in std::io::stdin().lines() {
                    print(&line?.split_whitespace().collect::<Vec<_>>())?;
                }
            } else {
                print(position)?;
            }
        }
        ["fakes", image, count, "--stars"] => {
            let exposure = open(Path::new(image), None)?;
            let fakes = vary(&exposure, number(count)? as usize, image);
            println!("{}", serde_json::to_string(&fakes)?);
        }
        ["fakes", image, count, faint, bright] => {
            let flux = [number(faint)?, number(bright)?];
            let fakes = choose(
                &open(Path::new(image), None)?,
                number(count)? as usize,
                flux,
                image,
            );
            println!("{}", serde_json::to_string(&fakes)?);
        }
        _ => return Err(Error::Input(USAGE.into())),
    }
    Ok(())
}

fn within(area: &str) -> Result<Area, Error> {
    let values = area.split(',').map(number).collect::<Result<Vec<_>, _>>()?;
    let [west, east, south, north] = values[..] else {
        return Err(Error::Input(format!("{area:?} is not W,E,S,N")));
    };
    Ok(Area {
        ra: [west, east],
        dec: [south, north],
    })
}

/// Stacks the images of a store in each band and [`Cell`].
fn stack_all(
    store: &Path,
    folder: &Path,
    days: f64,
    options: &Options,
    say: &impl Fn(String),
) -> Result<(), Error> {
    if !store.exists() {
        return Err(Error::Input(format!("no store {}", store.display())));
    }
    let store = Store::open(store)?;
    let threshold = store.threshold()?;
    std::fs::create_dir_all(folder)?;
    let least = options.get("--least").map(number).transpose()?;
    let least = least.map_or(FEW, |least| least as usize);
    let area = options.get("--within").map(within).transpose()?;
    for band in store.bands()? {
        let last = |images: Vec<Stored>| images.last().map_or(0.0, |image| image.mjd);
        let end = match options.get("--end") {
            Some(end) => number(end)?,
            None => last(store.taken(&band, [f64::MIN, f64::MAX])?),
        };
        let images = store.taken(&band, [end - days, end])?;
        let mut cells: BTreeMap<Cell, Vec<Stored>> = BTreeMap::new();
        for image in &images {
            for cell in image.grid().around(image.middle) {
                if area.is_none_or(|area| area.holds(cell.middle(), 0.0)) {
                    cells.entry(cell).or_default().push(image.clone());
                }
            }
        }
        for (cell, images) in cells {
            let window = [end - days, days];
            let Some(pack) = stack_of(&store, &images, cell, window, (least, threshold))? else {
                continue;
            };
            let name = &pack.header.name;
            pack.write(&folder.join(format!("{name}.pack")))?;
            say(pack.header.to_string());
        }
    }
    Ok(())
}

/// Looks for what moves in images taken together, in each [`Cell`].
fn drift_all(store: &Path, options: &Options, say: &impl Fn(String)) -> Result<(), Error> {
    if !store.exists() {
        return Err(Error::Input(format!("no store {}", store.display())));
    }
    let store = Store::open(store)?;
    let value = |name: &str, usual: f64| options.get(name).map_or(Ok(usual), number);
    let how = Drift {
        threshold: value("--threshold", 7.0)?,
        least: value("--least", FEW as f64)? as usize,
        slowest: value("--slowest", 0.1)?,
        backward: options.get("--backward").is_some(),
    };
    let (hours, times) = (
        value("--hours", 12.0)?,
        [value("--since", f64::MIN)?, value("--end", f64::MAX)?],
    );
    let area = options.get("--within").map(within).transpose()?;
    let mut images: Vec<Stored> = Vec::new();
    for band in store.bands()? {
        images.extend(store.taken(&band, times)?);
    }
    let cells = cells(&images).into_iter();
    let cells = cells.filter(|cell| area.is_none_or(|area| area.holds(cell.middle(), 0.0)));
    for cell in cells {
        let near = images.iter().filter(|image| cell.meets(image));
        let near: Vec<Stored> = near.cloned().collect();
        for group in together(&near, hours) {
            let telescope = Telescope::of(&group[0].name);
            let found = drift(&group, cell, &how)?;
            say(format!(
                "{} {}: {} images from {:.3}, {} found",
                cell.row,
                cell.column,
                group.len(),
                group[0].mjd,
                found.len()
            ));
            for one in found {
                println!("{}", one.line(telescope)?);
            }
        }
    }
    Ok(())
}

/// The telescope that took the image that a file is of.
fn telescope(path: &str) -> Telescope {
    let name = Path::new(path).file_name().unwrap_or_default();
    Telescope::of(&name.to_string_lossy())
}

fn number(text: &str) -> Result<f64, Error> {
    let number = text.parse();
    number.map_err(|_| Error::Input(format!("{text:?} is not a number")))
}

/// Options with a value, and switches.
struct Options(Vec<(String, String)>);

impl Options {
    fn read(arguments: &[&str], with_value: &[&str], switches: &[&str]) -> Result<Options, Error> {
        let mut options = Vec::new();
        let mut rest = arguments.iter();
        while let Some(name) = rest.next() {
            let value = if switches.contains(name) {
                ""
            } else if with_value.contains(name) {
                let missing = || Error::Input(format!("{name} needs a value"));
                rest.next().ok_or_else(missing)?
            } else {
                return Err(Error::Input(USAGE.into()));
            };
            options.push((name.to_string(), value.to_string()));
        }
        Ok(Options(options))
    }

    fn get(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|(own, _)| own == name);
        found.map(|(_, value)| value.as_str())
    }

    fn telescope(&self) -> Result<Telescope, Error> {
        self.get("--telescope")
            .map_or(Ok(Telescope::default()), str::parse)
    }

    /// The one that `SKYDIFF_BOOM` has if none is named.
    fn boom(&self) -> Result<Option<Boom>, Error> {
        let usual = std::env::var("SKYDIFF_BOOM").ok();
        let address = self.get("--boom").map(str::to_string).or(usual);
        address.map(|address| Boom::at(&address)).transpose()
    }

    fn model(&self, telescope: Telescope) -> Result<Option<Model>, Error> {
        Ok(match self.get("--model") {
            Some("none") => None,
            Some(path) => Some(Model::open(Path::new(path))?),
            None => Some(Model::of(telescope)?),
        })
    }
}

/// Each line of the file is the path of a job.
fn batch(
    folder: &str,
    jobs: &Path,
    options: &Options,
    say: &(dyn Fn(String) + Sync),
) -> Result<(), Error> {
    let mut survey = Survey::new(folder)?;
    if let Some(images) = options.get("--images") {
        survey.archive = Archive::new(images);
    }
    survey.archive.boom = options.boom()?;
    if let Some(together) = options.get("--together") {
        survey.together = number(together)? as usize;
    }
    let keep = options.get("--keep").map(number).transpose()?;
    let list = std::fs::read_to_string(jobs)?;
    survey.model = options.model(telescope(list.lines().next().unwrap_or_default()))?;
    let mut waiting = Vec::new();
    for path in list.lines().map(Path::new) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        if !survey.done(&name) {
            let job: Job = serde_json::from_slice(&std::fs::read(path)?)?;
            waiting.push((name.into_owned(), job));
        }
    }
    say(format!("{} images", waiting.len()));
    for some in waiting.chunks(AT_ONCE.max(2 * survey.together)) {
        let [good, bad] = survey.measure(some, say);
        say(format!("{good} measured, {bad} failed"));
        if let Some(keep) = keep {
            survey.tidy((keep * 1e9) as u64)?;
        }
    }
    Ok(())
}

fn one_program(text: &str, telescope: Telescope) -> Result<Option<i32>, Error> {
    Ok(match text {
        "all" if telescope == Telescope::Decam => {
            let why = "name one proposal of DECam, as all have too many images";
            return Err(Error::Input(why.into()));
        }
        "all" => None,
        text => {
            let unknown = || Error::Input(format!("{text:?} is no program"));
            Some(proposal(text).ok_or_else(unknown)?)
        }
    })
}

fn topic_name(options: &Options) -> Result<&str, Error> {
    let usual = options.telescope()?.topic();
    Ok(options.get("--topic").unwrap_or(usual))
}

fn kafka(options: &Options, topic: &str) -> Result<Option<Topic>, Error> {
    let file = options.get("--kafka").map(Path::new);
    file.map(|file| Topic::open(topic, file)).transpose()
}

fn topic(options: &Options) -> Result<Option<Topic>, Error> {
    if options.get("--topic").is_some() && options.get("--kafka").is_none() {
        return Err(Error::Input("--topic needs --kafka".into()));
    }
    kafka(options, topic_name(options)?)
}

fn watch(
    program: &str,
    folder: &str,
    options: &[&str],
    say: &(dyn Fn(String) + Sync),
) -> Result<(), Error> {
    let with_value = [
        "--since",
        "--kafka",
        "--topic",
        "--telescope",
        "--stacks",
        "--detectors",
        "--near",
        "--together",
        "--keep",
        "--boom",
    ];
    let options = Options::read(options, &with_value, &["--once"])?;
    let mut survey = Survey::new(folder)?;
    survey.telescope = options.telescope()?;
    survey.program = one_program(program, survey.telescope)?;
    survey.model = Some(Model::of(survey.telescope)?);
    survey.topic = topic(&options)?;
    survey.archive.boom = options.boom()?;
    if let Some(lengths) = options.get("--stacks") {
        let stacks = lengths.split(',').map(|days| {
            let (days, name) = (number(days)?, format!("{}_{days}d", topic_name(&options)?));
            let topic = kafka(&options, &name)?;
            Ok(Stacks { days, topic })
        });
        survey.stacks = stacks.collect::<Result<_, Error>>()?;
    }
    if let Some(since) = options.get("--since") {
        survey.since = parse_mjd(since).ok_or_else(|| {
            Error::Input(format!(
                "{since:?} is not a date such as 2026-12-28T03:00:00"
            ))
        })?;
    }
    if let Some(together) = options.get("--together") {
        survey.together = number(together)? as usize;
        survey.shelf = Shelf::new(12 * survey.together.max(1));
    }
    if let Some(keep) = options.get("--keep") {
        survey.keep = (number(keep)? * 1e9) as u64;
    }
    if let Some(detectors) = options.get("--detectors") {
        let detectors = detectors.split(',').map(|d| Ok(number(d)? as i32));
        survey.detectors = Some(detectors.collect::<Result<_, Error>>()?);
    }
    if let Some(near) = options.get("--near") {
        let values = near.split(',').map(number).collect::<Result<Vec<_>, _>>()?;
        let [ra, dec, radius] = values[..] else {
            return Err(Error::Input(format!("{near:?} is not RA,DEC,RADIUS")));
        };
        survey.near = Some(([ra, dec], radius));
    }
    survey.run(options.get("--once").is_some(), say)
}
