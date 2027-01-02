# skydiff-alerts

Alerts for what changed on the sky, from the calibrated images of the Roman Space Telescope, or of [NIRCam on JWST](#jwst), that enter the public archive at [MAST](https://archive.stsci.edu), from those of [DECam](#decam) at [NOIRLab](https://astroarchive.noirlab.edu), and from those of [ZTF](#ztf) in a folder. It looks for new images, subtracts earlier ones of the same sky, scores what is left, links it to objects and writes alerts in the format of [RAPID](https://github.com/Caltech-IPAC/rapid), so that brokers that read RAPID's alerts read these too. It runs on CPUs and needs nothing but the images.

```
skydiff-alerts watch all survey --since 2026-12-28T00:00:00 --kafka kafka.properties
```

makes alerts for each image that the archive gets from that date on, until it is stopped, and sends them to Kafka. If it is started again, it goes on where it was. The number of a program in place of `all` takes only its images. The folder `survey` then holds

| | |
|---|---|
| `alerts/` | an Avro file for each image, or more if later exposures confirm more of its detections |
| `packs/` | what was measured in each image: candidates, and maps that give the flux at any other place |
| `store.sqlite` | the images, detections, objects and light curves |
| `catalog.jsonl` | the images that the archive has |
| `images/` | images from the archive, up to 500 GB of them (`--keep`) |
| `stacks/` | the same for [stacks](#stacks) of each length, with `--stacks` |

`--detectors 1,2,3` takes some of the 18 detectors, to share a survey between computers, and `--near 36.5,-4.6,0.5` takes a part of the sky, here within half a degree.

## Kafka

`--kafka` takes a client properties file, the same as RAPID gives to those who read its alerts, with at least `bootstrap.servers=HOST:PORT`. `--topic` names the topic, `roman_alerts` if it is left out.

- Each alert is a message of its own, in the same form as RAPID's: a zero byte, the number of the schema (10) in four bytes, and the alert in Avro without its schema. A consumer of RAPID's alerts reads them as they are.
- The key is the number of the object, so the alerts of one object stay in order.
- An alert counts as sent once the brokers have it. If they do not answer, the images go on being measured, and what waits is sent when they are back. If the program is stopped between the two, some alerts can come twice, with the same `diaSourceId`.
- Images are measured side by side as they come, the oldest first, and the alerts of a visit are sent when a detector's last exposure of it is measured. The archive is asked for new images every minute.

## How it works

1. **References.** For each new image, up to 16 earlier ones in the same filter, of any program, are chosen so that as much of it as possible is covered eight times. They are at least half a day older, and the oldest come first, so that a new source is not in them for long. Those that are out of focus are left out, and others take their place.
2. **Subtraction.** Roman's pixels are wider than its PSF, so no image can be resampled to another without errors on bright sources. The references are instead solved for the sky between their pixels, on a grid twice as fine, and that sky is brought to the PSF of the new image and compared with each of its pixels. Stars are too sharp for any grid, so they are fitted in all references together, taken out, and put back with the new image's own PSF. What its PSF still misses is measured on the stars of the image, as it varies over the detector, and added to the light of all sources. The new image itself is not touched: its noise stays independent from pixel to pixel, and a new source has its PSF.
3. **Errors.** The difference has the noise of both sides, measured on blank sky, and an error for bright sources, measured on the sources of the same image. On the light of a galaxy or a star, only larger changes are significant.
4. **Detection.** Sources at five times their error or more, brighter or fainter than before, are fitted with the PSF.
5. **Score.** Decision trees give each a score from 0 to 1 from 34 features: its shape in the difference and in the image before anything was done to it, how much light the references have there, streaks and bright stars nearby, flagged pixels, and what the same pixels had in the exposures just before and after, of other parts of the sky. The last ones find hot pixels and the afterglow of bright stars. A small network then looks at the cutouts of those that are not already unlikely, and gives two fifths of the logarithm of the odds.
6. **Other exposures.** Exposures of the same night that hold the same place raise the score of a source that is in all of them and lower that of one that is not. On bright galaxies and around bright stars they count less, and on the spikes of bright stars not at all, as what a subtraction leaves there is in all of them too. A source that is a little further along a line in each exposure moves, as objects beyond Neptune do, and is supported by that.
7. **Objects.** A detection within 0.135″ of an object, or 0.2″ if its score is below 0.3, belongs to it, unless the object has another one in the same image. Each object is measured in all images of its place, before and after its detection. Small errors of the images' coordinates are taken out. An image whose own fit to the stars of the sky is poor takes the coordinates of a reference. Later images have the object in their references too, which takes a part of its flux away or all of it. A pack tells how much each reference counts at each place, and what the object had in it is known from its earlier fluxes, so that part is added back. All fluxes of a light curve then count from before the first detection.
8. **Alerts.** Detections with a score of 0.3 or more are written with the history of their object, its fluxes in all images, and cutouts of the new image, the reference and the difference. This is done when all exposures that a detector took in a visit are measured.

## How well it works

400 sources were added to each of 830 real images, and up to 300 stars were made brighter or fainter in a copy of each. The model was trained on 600 of them, and these are results for 211 of the others, of detectors that it was not trained on. The depth is the error of a flux on blank sky. "False" is the number per image of detections that were not added, that the other exposure of the visit does not have, and that are not at a known variable star. The last columns are the shares found with a score above 0.3, of sources with a flux of 20–50 times the depth on blank sky, and of more than 50 times on the centres of galaxies and stars.

| Field | Program | Filter | Depth (nJy) | False | On blank sky | On centres |
|---|---|---|---|---|---|---|
| Large Magellanic Cloud | 1008 | F062 | 80 | 15 | 0.66 | 0.67 |
| Large Magellanic Cloud | 1018 | F146 | 47 | 35 | 0.91 | 0.99 |
| Large Magellanic Cloud | 1028 | F146 | 68 | 6 | 0.78 | 0.86 |
| Galactic center | 1054 | F184 | 578 | 127 | 0.68 | 0.90 |
| Kepler field | 1007 | F146 | 171 | 0 | 0.54 | 0.44 |
| COSMOS | 1049 | F062 | 152 | 2 | 0.96 | 0.31 |
| COSMOS | 1049 | F158 | 90 | 0 | 0.97 | 0.72 |
| COSMOS | 1095 | F158 | 43 | 0.5 | 1.00 | 0.81 |
| High-latitude survey | 1400 | F129 | 18 | 4 | 0.85 | 0.77 |
| High-latitude survey | 1400 | F213 | 75 | 7 | 0.95 | 0.62 |

- Over all 78 combinations of 29 programs and their filters, the median is 2.5 false detections per image, and the most is 127, toward the Galactic center.
- Shares count places that no reference covers as not found.
- What is left of the light of a bright star or galaxy is about 2–4% of it, and its error says so. A new source on a bright nucleus has to be brighter than that.
- On an AMD EPYC 7763 with 8 threads per image, a full `4088 × 4088` Roman SCA takes **12–27 s** in sparse fields, **35 s** in the Galactic Bulge, and **75 s** in the LMC, using 2–4 GB of memory (see [Benchmarks](../docs/benchmarks.md)).

## One step at a time

`watch` does this:

```
skydiff-alerts search 1400 2026-12-28T00:00:00 catalog.jsonl   # what the archive got since then
skydiff-alerts plan catalog.jsonl 61402.0 jobs                 # a job for each image since then (MJD)
skydiff-alerts measure jobs/NAME.json packs/NAME.pack          # subtract and measure
skydiff-alerts link store.sqlite packs/*.pack                  # link to objects
skydiff-alerts alerts store.sqlite alerts                      # write what was not yet written
```

Only `measure` takes long, and its jobs do not depend on each other. [`osg`](osg) runs them on HTCondor. Each needs about 2 GB of images, which it gets from the archive. `batch` measures a list of jobs, several at a time, and goes on where it was if it is started again.

`alerts` with `--each` writes one message per file in a folder for each day, as [BOOM](https://github.com/boom-astro/boom) reads them.

## JWST

```
skydiff-alerts watch all survey --telescope jwst --since 2026-12-28T00:00:00 --kafka kafka.properties
```

does the same for images of NIRCam, with a folder of their own. `search` and `alerts` take `--telescope jwst` too, and the other steps tell by the names of the images.

- The first start asks the archive for all images of NIRCam, which takes some minutes. After that it asks every ten minutes.
- An image counts as new when it becomes public. For about half of them that is a year after they were taken.
- Only images of whole detectors, in focus and of a fixed place on the sky are taken. MIRI is not read.
- References are mostly from other programs, so that the number of a program in place of `all` only tells which images are new.
- Alerts have the schema of Roman's, for the topic `jwst_alerts` if `--topic` does not name another. `detector` is 1–5 for NRCA1–4 and NRCALONG, and 6–10 for those of module B. `observationId` has the whole name of the exposure. The statistics for each filter in `diaObject` are for Roman's filters, and stay empty.
- The scores are from an earlier model for Roman, which finds more of the faint sources here than the present one. In 60 images of COSMOS-Web, with references from half a year earlier, 11 of 16 published supernovae get alerts, and there is about one other alert per image. Of sources added at 10 to 20 times the error, 92% get one on blank sky and 80% on other light.
- Where only two older images cover a place and disagree, the new one decides, as bad pixels can be dark there. A source that is already in one of the two is then missed.
- Stacks are made on 0.025° of the sky for the short wavelengths and 0.05° for the long ones. Of sources added to all exposures of a visit in nine fields, 73% of those at 5 to 7 times the error of a stack of one day get an alert from it or from one of its images, where the images alone show 54%. Fluxes are 1% too low, and up to 5% in F090W. There is one other likely alert in five stacks.

## ZTF

```
skydiff-alerts watch all survey --telescope ztf --kafka kafka.properties
```

makes alerts for the images that are put into `survey/images`, under the names that [IRSA](https://irsa.ipac.caltech.edu/data/ZTF/docs/ztf_explanatory_supplement.pdf) gives them: each exposure of a quadrant (`…_sciimg.fits`) with its mask (`…_mskimg.fits`), and the reference image of the field, filter and quadrant (`…_refimg.fits`). An exposure waits until the folder has both. Write a file under another name and rename it once it is complete. Nothing in that folder is removed. `search` reads the folder of `--images`.

- ZTF's pixels sample its PSF well enough to resample the reference, so the two images are matched with SFFT as in [`skydiff`](../README.md), and convolved with each other's PSF. The noise of the difference is made independent from pixel to pixel again. The reference in the cutouts is the one before that.
- Some images are only for ZTF's partners or for Caltech. `programCategory` of an alert has the number of its image (`PROGRMID` in the header: 1 for everyone, 2 for partners, 3 for Caltech), or the largest one of a stack's images, and its history only has what those who may see it may see. Alerts without a number are for the fewest.
- The new image does not need to be from after the reference. An object that is in the reference has only its change in the alerts.
- The score is from a [model](#training) of its own with the same design as Roman's, and alerts are sent from 0.3 on. In 243 images of field 679 in the r band, scored by models that have not seen these nights, 99.9% of the sources added to blank sky and to galaxies that are found at five times their error or more get an alert, as do 99.6% of the changes of stars. There are five other alerts per image, where all detections at five times their error are 164. In 46 images in g, r and i of 29 fields that the models have not seen, 98.4% of the added sources get one, with five alerts per image, flashes of satellites aside, at places where ZTF has sent none and no asteroid is known. Alerts of stacks are sent from 0.55 on, above the 0.5 that they give to what they find on known sources.
- The model was trained on stars only and turns down the coma of a comet. What is round but wider than a star, where the reference has nothing, gets a score of at least 0.9.
- Satellites that turn flash along a straight line. Where six or more likely detections on blank sky are within two pixels of one, and at least one in twelve of them all, the score of what is on that line is divided by four, so that none gets an alert from that image alone.
- Detections belong to the same object within 0.9″ to 1.8″. Stacks are made on 0.9° of the sky. In stacks of two to four images of a night, 66% of the added sources at 5–7 times the error of the stack get an alert from it or from one of its images, where the images alone give 45%. There are three to four other alerts for each stack of a whole cell.
- Alerts have the schema of Roman's, for the topic `ztf_alerts` if `--topic` does not name another. `program` is the field, `detector` is 1–64, and `observation` is the night. The statistics for each filter in `diaObject` stay empty.
- An image takes about ten seconds of one CPU core.

## DECam

```
skydiff-alerts watch 2025B-589422 survey --telescope decam --since 2027-01-01T00:00:00 --boom http://localhost:4000
```

makes alerts for the images of a proposal as [NOIRLab's archive](https://astroarchive.noirlab.edu) gets them (`…_ooi_…fits.fz`, with the masks `…_ood_…`). Only public images are found.

- Each of the 61 detectors that work is an image of its own, `…_ccd28` for the 28th, and is compared with up to eight earlier images of the proposal. They are added up on the pixels of the new image, weighted by how well each shows a faint source, and the sum is matched to it as for [ZTF](#ztf). On four detectors, eight references reached 0.6 mag deeper than one.
- The zero points in *g*, *r*, *i* and *z* are measured with the stars of Gaia on six detectors of an exposure, as quick reductions have none and others can be wrong. Other filters need one in the header. `--boom`, or `SKYDIFF_BOOM` in the environment, is the address of the API of a [BOOM](https://github.com/boom-astro/boom) that has `Gaia_DR3` or `Gaia_DR4`, and `SKYDIFF_BOOM_USER` and `SKYDIFF_BOOM_PASSWORD` are the login. Public servers are asked if there is none or it does not answer. The colors of Gaia were matched to the magnitudes of DES for 2900 stars, which scatter by 0.01 to 0.02 mag.
- The archive only has whole exposures, of 320 MB. They are fetched ahead of their turn, six at a time, and are removed as `--keep` says. An exposure is measured once: if it is calibrated again later, that version is left out.
- The score is from a [model](#training) of its own with the same design as Roman's, and alerts are sent from 0.7 on. In 228 images of a field that it was not trained on, 99.7% of the added sources that are found at five times their error or more get an alert, as do as many of the changes of stars. Without added sources there are three alerts per image on four nights of that field, and a little over one of them is at a place where no other exposure has one. All six transients that had been reported in the field and were still bright enough get alerts.
- Near the edges of a detector the flux of a star changes by up to several percent from one exposure to the next, so what stars leave counts 4.5 times more 25 pixels from an edge, and twice 50 pixels from it.
- Stacks are made on 0.24° of the sky. Over those four nights the error of blank sky in g is 205 nJy, where the middle one of the images has 469, and there is one likely source in five stacks that no image shows alone.
- Alerts have the schema of Roman's, for the topic `decam_alerts` if `--topic` does not name another. `program` is the number of the proposal, `detector` is 1–62, `observation` is the date and `visit` the time. The statistics for each filter in `diaObject` stay empty.

## A large part of the sky

Many computers can link different areas at the same time:

```
skydiff-alerts images all.sqlite --part 1999 packs/*.pack      # every image, but not what changed
cp all.sqlite 1.sqlite                                      # for each area
skydiff-alerts link 1.sqlite --part 1 --within 149.8,150.1,2.0,2.3
skydiff-alerts alerts 1.sqlite alerts --each
```

`--within` takes two right ascensions and two declinations. Each area needs a number of its own from 0 to 1999, so that no two objects or detections have the same.

## Stacks

```
skydiff-alerts watch all survey --since 2026-12-28T00:00:00 --kafka kafka.properties --stacks 7,30
```

also adds up the differences of many images, to find sources that are too faint for each of them, here over 7 and over 30 days. Each length has a topic of its own, such as `roman_alerts_7d`, and a folder of its own, such as `stacks/7d`.

- A window starts with the first image of a place in a band that is in no other window yet. Its stack is made once the window is over, no image of it is still to be measured, and the archive has had nothing new there for half a day. What comes later than that is in no stack.
- A window ends early with 200 images, as all of them are in memory at once.
- Where a longer window has no other images than a shorter one, only the shorter stack is made.
- An object has the number that it has in single images. New ones get a number that no image uses.
- The first start with `--stacks` also makes the stacks of all images that the store already has.

`stack` does the same for one window at a time. It takes the packs of a store and subtracts nothing again, so that a stack of 30 images takes seconds:

```
skydiff-alerts stack store.sqlite stacks 7                     # the last 7 days of the store; --end takes other ones
skydiff-alerts link stacks.sqlite stacks/*.pack                # a store of their own
skydiff-alerts follow stacks.sqlite store.sqlite               # objects of single images keep their numbers
skydiff-alerts alerts stacks.sqlite alerts --stacks --each
```

There is one stack for each filter and 0.1° of the sky (0.9° for ZTF, 0.24° for DECam) with at least three images (`--least`), and `--within` takes a part of the sky. A stack is a pack too, so `show`, `flux` and `maps` read it.

- **Fluxes** are those of a source that was there in all images of the stack and in no reference from before them. References from within the time of the stack have the source too: what they take away is put back, and an image that has lost more than 70% is left out.
- **Errors** of blank sky get smaller with more images, by as much as the sky of the stack shows. Those on stars and galaxies do not, as a subtraction leaves the same there each time.
- **The same pixels.** Exposures of a visit, and often of the next visits, have a source on the same pixels of a detector, whose flaws add up like a source. `nPlaces` tells how many different places there are, and `restSnr` what is left without the best of them.
- **The same references.** A flaw of the references is in all images of a stack. In the differences of the references themselves it has the other sign: `refDiffFlux`. ZTF's references have none, so there it is the flux in the first 16 images of the place or more, taken at least 30 days before the stack, with the other sign.
- **Scores** are not from a model yet but from a rule with these numbers: 0.9 on blank sky, 0.5 on a star or galaxy, and 0.05 for what fails, such as what is more than 1.25 times as wide as a source, what one image shows better alone, or what gets fainter where the references have no differences of their own to check it with. What alerts of single images already show gets 0.

Alerts of stacks have a record `stack` in addition, with the names that the alerts of Argus have for the length of the stack (`alertCadence`), its start, end and mean time, and its exposure time. Objects, detections and fluxes have the mean time of the images that are on the place, as a stack does not have the same ones everywhere. Their schema has the number 1000010 in Kafka, and they need a topic of their own. They only have a cutout of the difference.

## Difference images

A pack holds a map of its image for searches that add up many exposures: at each pixel, the flux that a source would have there, and its error. `maps` writes both as images with sky coordinates, in nanojanskys:

```
skydiff-alerts plan catalog.jsonl 0 jobs --apart 1             # compare with images at least an hour before or after
skydiff-alerts batch survey jobs.txt                           # subtract and measure
skydiff-alerts maps survey/packs/NAME.pack NAME.fits           # write the maps
```

The fluxes are those of the PSF fitted at the middle of the pixel, so they need no other filter. `--apart` keeps slow objects: what moves 1″ per hour, as beyond Neptune, would take most of its own light away in exposures minutes apart. With later images as references too, the first visit of a place has a difference as well.

`repack` writes packs of the old format in the new one, with the same values. They do not tell how much each reference counts, so the fluxes of their light curves stay those of the differences. `show` prints what a pack holds as JSON, `flux` gives the flux at any place in it, and `moving` lists what moves slowly.

## Objects beyond Neptune

```
skydiff-alerts drift store.sqlite --within 150.0,150.2,2.1,2.3 > found.jsonl
```

finds slow objects that are too faint for one exposure. It adds up the maps of at least three exposures (`--least`) that were taken within 12 hours (`--hours`), in all bands at once, along each path that an object 28 to 150 au away can have. Bands count by the sunlight that reddish ice sends back. Each line has the mean time of the exposures that the object is in, its place then, the speed in arcseconds per hour east and north, the significance, and the flux in each band. The `link_tracks` task of [BOOM](https://github.com/boom-astro/boom) links them to orbits: with `stacks`, it reads the file as it is.

- The references must be from another time, so that they do not have the object at the same place: an hour or more for `--apart`.
- Significances are over the scatter of the sky along the same path, in the squares of the search and right beside each detection. An object has to be there in both halves of the time and without its best exposure, and gain from being followed. Fainter detections with a path that crosses that of a brighter one are left out.
- Long exposures blur what moves. Images are added up along the trail, and fluxes are those of the whole trail for the width of the sources in each image.
- `--backward` takes all speeds the other way around, where nothing moves. What it finds is false, and tells how many of the others are. About 90 degrees from the Sun, where distant objects turn around, some speeds are possible both ways, and it finds real objects too.
- Each exposure takes about 0.2 GB of memory, and the time grows with the square of the hours: with 16 cores, 3 minutes for a NIRCam visit of two hours and 15 for a Roman detector over 14 hours. Runs at the same time on a shared disk each need a copy of the store.

Objects at 30 to 70 au that were hidden in real images, with their trails:

| | brighter than | found | flux over the true one |
|---|---|---|---|
| NIRCam, a visit of two hours | AB 28.0 | 80 of 89 | 1.02 |
| Roman, two detectors with 120 exposures in 14 hours | AB 28.5 | 65 of 67 | 0.97 |

The other way around, it finds two or three false ones in each of these sets, all below a significance of 7.5.

## Training

The model is in [`model`](model), with the script that trains it. It needs jobs with sources added to them, which `fakes` chooses:

```
skydiff-alerts fakes images/NAME_cal.asdf 400 250 100000       # the "fakes" of a job
skydiff-alerts fakes images/NAME_cal.asdf 300 --stars           # changes of stars, for other jobs of the same images
skydiff-alerts measure jobs/NAME.json packs/NAME.pack --model none
python model/train.py jobs packs model/roman.json --stars star-jobs star-packs --variables variables.txt --false false.txt --test 7,9
```

All exposures of a visit should get the same sources. Those with a flux that is far from what was added, as on a cosmic ray, are left out. Everything else that is found counts as false, but little if it is in more than one of them, and not at all if it is at a place of `variables.txt`: known variable stars, and what was found at three visits or more, as most of that varies too. What is known to be false counts more than the rest, if `--false` has its image and place. For Roman these are bright spots on the spikes of stars, which turn with the telescope from one visit to the next, and places on a stripe of the difference that no source stands out from. The trees go to `roman.json` and the network to `roman.net`. ZTF's model is trained with `--pixel 1.01 --threshold 0.3 --comets 0.9`, and its `variables.txt` also has the asteroids that [SkyBoT](https://ssp.imcce.fr/webservices/skybot/) gives for each image. DECam's is trained with `--pixel 0.263 --threshold 0.7`.

## The alerts

They follow version 00.10 of RAPID's schemas, which are in [`schema`](schema) with their license. Fluxes are in nanojanskys. What differs:

- Numbers of objects and detections start at 8 000 000 000 000 000, so that they cannot be mistaken for RAPID's.
- `pipelineVersion` starts with `skydiff-alerts`, and `reliabilityVersion` names the model.
- `refStarMatches` and `refGalaxyMatches` have the three nearest stars and galaxies within 5″ in the references of the image itself, which are deeper than any catalog. `classStar` tells how likely it is a star, from how much of its light is in its core.
- `isSSCandidate` is true if the exposures of a night show that the source moves. RAPID has it for known objects only.
- `psfFlux` is the whole flux of the object, with what the references have of it, in the detection, the history and the forced photometry. `refFlux` is without that part.
- `refMayContainObject` is true only if a reference is not older than the first detection of the object and what it has of the object is not known, so that the flux is only a change.
- Matches with other catalogs and with solar system objects are left empty.
- `sharpness`, `roundness1` and `roundness2` are those of DAOFIND with the settings of RAPID. The aperture has a diameter of 3 pixels, and its flux is that of the whole PSF.
- `prvDiaForcedSources` has the flux of the object in every image before the alert.

## Limits

- Many alerts are still false, mostly around bright stars.
- The first image of a place has nothing to be compared with, and makes no alerts.
- A source that was already there in the references, such as a supernova that lasts longer than the survey, only shows its change.
- Asteroids leave trails in minutes and get low scores. What moves less than 10″ per hour is found, but its alerts do not say how fast, as the format has no place for it: `moving` does.
- The model was trained on sources of 250 to 100 000 nJy, and on stars that change by 5% to ten times their light.

## Further documentation

- [Operations, full CLI, OSG/HTCondor & `store.sqlite` schema](../docs/alerts-operations.md)
- [RAPID Avro alert schema, Kafka wire format & BOOM integration](../docs/alert-schema.md)
- [Algorithms & undersampled scene architecture](../docs/algorithms.md)
- [Benchmarks & reproducibility](../docs/benchmarks.md)
