# `skydiff-alerts` Operations & CLI Reference

`skydiff-alerts` is a standalone Rust binary that polls MAST for calibrated Roman WFI or JWST NIRCam exposures, NOIRLab for those of DECam, or a folder for those of ZTF, runs image subtraction and real/bogus scoring, maintains a SQLite object/light-curve store, stacks multi-epoch differences, and publishes RAPID-compatible Avro alerts to disk or Kafka.

---

## Complete CLI Reference

### Continuous Survey Mode

```bash
skydiff-alerts watch PROGRAM FOLDER \
  [--telescope roman|jwst|ztf|decam] \
  [--since YYYY-MM-DDTHH:MM:SS] \
  [--kafka FILE] [--topic NAME] \
  [--detectors 1,2,...] \
  [--near RA,DEC,RADIUS_DEG] \
  [--stacks DAYS,...] \
  [--together N] \
  [--keep GB] \
  [--boom URL] \
  [--once]
```

| Argument / Flag | Default | Description |
|---|---|---|
| `PROGRAM` | required | Integer program number, or `all` for every public program. For DECam, a proposal such as `2025B-589422`; its references are its own images. For JWST, references are always searched across all programs; `PROGRAM` filters only which new images generate alerts. |
| `FOLDER` | required | Working directory holding `catalog.jsonl`, `images/`, `packs/`, `alerts/`, and `store.sqlite`. Resumes cleanly on restart. |
| `--telescope NAME` | `roman` | `roman` (`*_cal.asdf`, polls every 60 s, default topic `roman_alerts`) or `jwst` (`*_cal.fits`, polls every 600 s, default topic `jwst_alerts`) or `ztf` (`*_sciimg.fits` with `*_mskimg.fits` and `*_refimg.fits` in `FOLDER/images`, which is read every 60 s and never emptied, default topic `ztf_alerts`) or `decam` (`*_ooi_*.fits.fz` with `*_ood_*.fits.fz`, polls every 60 s, default topic `decam_alerts`). |
| `--since DATE` | now | UTC ISO timestamp (`YYYY-MM-DDTHH:MM:SS`). Only images filed/released (for ZTF, put into the folder) on or after this time are measured. |
| `--kafka FILE` | none | librdkafka client properties file (at minimum `bootstrap.servers=HOST:PORT`). Alerts remain unsent and retry every 60 s if brokers are unreachable. |
| `--topic NAME` | `roman_alerts` / `jwst_alerts` / `ztf_alerts` / `decam_alerts` | Override Kafka topic (requires `--kafka`). |
| `--detectors LIST` | all | Comma-separated detector numbers (`1..=18` for Roman WFI, `1..=10` for JWST NIRCam, `1..=64` for ZTF, `1..=62` for DECam). Useful for partitioning a survey across hosts. |
| `--near RA,DEC,R` | whole sky | Restrict to images whose centers fall within `R` degrees of `(RA, DEC)`. |
| `--stacks DAYS,...` | none | Also stack the differences of each place over windows of `DAYS` days, for each length given, and send what they show to the topic `TOPIC_DAYSd`. |
| `--together N` | `2` | Number of images measured concurrently inside one process. They share its threads (`RAYON_NUM_THREADS`). |
| `--keep GB` | `500` | Disk cache cap for `images/` (oldest unused files are evicted after every visit). |
| `--boom URL` | `SKYDIFF_BOOM` | DECam only: address of the [BOOM](https://github.com/boom-astro/boom) API whose `Gaia_DR4` or `Gaia_DR3` collection gives the stars for the zero points, such as `http://localhost:4000`. The login comes from `SKYDIFF_BOOM_USER` and `SKYDIFF_BOOM_PASSWORD`. Without a BOOM, or if it does not answer, the public Gaia servers of GAVO and ESA are asked. |
| `--once` | off | Process everything currently available and exit instead of polling continuously. |

### Step-by-Step Pipeline Commands

| Command | Purpose |
|---|---|
| `search PROGRAM SINCE CATALOG [--telescope NAME] [--images DIR]` | Query MAST for images released since `SINCE` (UTC), ask NOIRLab for DECam, or for ZTF read `DIR` (default `images`), and append new entries to `CATALOG` (JSONL). |
| `plan CATALOG SINCE JOBS [--apart HOURS]` | Write one job JSON per image filed since `SINCE` (MJD) into `JOBS/`. `--apart HOURS` enables using both earlier and later references separated by at least `HOURS` (useful for TNO/slow-mover searches and first-visit differences). |
| `measure JOB PACK [--images DIR] [--model FILE] [--boom URL]` | Subtract references from one science image and write a compressed `.pack`. Use `--model none` to skip scoring (e.g. when generating training data). |
| `batch FOLDER JOBS [--images DIR] [--together N] [--keep GB] [--model FILE] [--boom URL]` | Run all unfinished jobs listed in `JOBS` (one path of a job file per line), resuming where a prior run stopped. |
| `score [--model FILE] PACK...` | Re-score existing `.pack` files with a new or updated model without re-subtracting. |
| `repack PACK...` | Convert legacy-format `.pack` files to the current tiled format in place. |
| `link STORE PACK...` | Ingest `.pack` files into SQLite `STORE`, link detections to objects, update multi-exposure scores, and run forced photometry + reference-flux recovery. |
| `follow STORE EARLIER` | Carry over object IDs from an earlier `Store` so object IDs remain stable across re-runs. |
| `alerts STORE FOLDER [--each] [--stacks] [--telescope NAME] [--kafka FILE] [--topic NAME]` | Write unsent alerts above threshold to `FOLDER` (and optionally Kafka). `--each` writes one `.avro` file per alert under `FOLDER/YYYYMMDD/<diaSourceId>.avro` (BOOM ingestion layout). `--stacks` uses the stack schema (`1_000_010`). |

### Stacking & Sharded Linking Commands

| Command | Purpose |
|---|---|
| `stack STORE FOLDER DAYS [--end MJD] [--within W,E,S,N] [--least N]` | Coadd difference-image `.pack` flux/error maps over `DAYS` days ending at `--end` (default: latest image in `STORE`) on cells (`0.1°` wide for Roman) per band with at least `--least` (default `3`) images. Writes stack `.pack` files into `FOLDER`. |
| `drift STORE [--hours N] [--within W,E,S,N] [--since MJD] [--end MJD] [--least N] [--threshold N] [--slowest N] [--backward]` | Shift and stack: add up the maps of at least `--least` (default `3`) exposures within `--hours` (default `12`) in all bands along the paths of objects at `28–150 au`, and print each detection with its rate as a line of JSON. |
| `images STORE [--part N] PACK...` | Register image headers into `STORE` without linking candidates (step 1 of multi-node sharded linking). |
| `link STORE --part N --within W,E,S,N` | Link only candidates within `[W, E] × [S, N]` degrees using shard number `N` (`0..=1999`) so object and source IDs never collide across shards. |

### Inspection & Training Utilities

| Command | Purpose |
|---|---|
| `show PACK` | Dump a `.pack` header and candidates as JSON. |
| `flux PACK [RA DEC]` | Query matched-filter flux and error (nJy) at one `(RA, DEC)` or a list on stdin. |
| `maps PACK FITS` | Export per-pixel PSF-fitted flux and error maps as FITS images with WCS. |
| `moving STORE` | Export slowly moving detections (up to `10″/hr`) from `STORE` as CSV. |
| `model` / `features` | Print the active bundled model name (`roman-5`) or the 34 ordered feature names. |
| `fakes IMAGE COUNT FAINT BRIGHT` / `fakes IMAGE COUNT --stars` | Generate injection lists for model training and completeness tests: synthetic transients between `FAINT` and `BRIGHT` nJy, or variable stars with `--stars`. |

---

## Resource Sizing & Parallelism

- **Memory**: Each Roman `4088 × 4088` SCA `measure` job uses `2.3–4.3 GB` RAM peak.
- **Threads**: One `measure` job scales well up to ~8–16 Rayon threads (`RAYON_NUM_THREADS=8`). On a 64-core node, the 18 detectors of an exposure at the same time, each a process with `RAYON_NUM_THREADS=8`, take `24–63 s` in sparse fields, `92 s` in the bulge and `176 s` in the LMC. One process with `--together 18` is nearly as fast: on 128 cores of an EPYC 9534 it takes `17–90 s`, and 18 processes `14–77 s`.
- **Stack size**: `skydiff-alerts` runs inside a `64 MB` main thread stack (`STACK = 64 << 20`) to accommodate deep recursion/stack buffers.

---

## Scaling Out on HTCondor / OSG (`alerts/osg/`)

Because `measure` jobs are completely independent, large backlogs can be fanned out across HTCondor or OSG using the templates in [`alerts/osg/`](https://github.com/boom-astro/skydiff/tree/main/alerts/osg):

1. Generate jobs locally:
   ```bash
   skydiff-alerts search all 2026-12-28T00:00:00 catalog.jsonl
   skydiff-alerts plan catalog.jsonl 61402.0 jobs
   ls jobs/*.json | xargs -n1 basename -s .json > jobs.txt
   mkdir -p packs logs
   ```
2. Submit with [`alerts/osg/measure.sub`](https://github.com/boom-astro/skydiff/blob/main/alerts/osg/measure.sub) and [`alerts/osg/measure.sh`](https://github.com/boom-astro/skydiff/blob/main/alerts/osg/measure.sh):
    - Uses `/cvmfs/singularity.opensciencegrid.org/boom-astro/skydiff:latest` (synced from `ghcr.io/boom-astro/skydiff`).
    - Requests `4` CPUs (`RAYON_NUM_THREADS=4`), `5 GB` RAM, `8 GB` scratch disk, downloads images from MAST inside the job, writes `packs/$(name).pack`, and removes scratch images on exit.
    - Retries up to 3 times on transient archive/network failures (`max_retries = 3`).
3. Link packs locally or sharded by sky region (`images` + `link --part N --within ...`), then emit alerts with `alerts`.

---

## Querying `store.sqlite` Directly

`store.sqlite` uses WAL mode (`synchronous = NORMAL`) and five tables defined in [`alerts/src/store.rs`](https://github.com/boom-astro/skydiff/blob/main/alerts/src/store.rs):

| Table | Primary Key | Key Columns |
|---|---|---|
| `images` | `id` | `name` (unique), `band`, `detector` (`0` for stacks, `1..=18` Roman, `1..=10` JWST, `1..=64` ZTF, `1..=62` DECam), `mjd`, `ra`, `dec`, `north`, `east`, `depth`, `pack`, `access` (who may see one of ZTF: `1` everyone, `2` its partners, `3` Caltech) |
| `objects` | `id` | `zone` (1″ Dec strip), `ra`, `dec`, `ra0`, `dec0`, `weight` |
| `sources` | `id` | `object`, `image`, `candidate`, `ra`, `dec`, `flux`, `error`, `score` (single-image), `trust`, `total` (multi-exposure score), `north`, `east` (proper motion if moving), `sent` (MJD when emitted), `mjd` (exact per-place date for stacks) |
| `forced` | `(object, image)` | `flux`, `error`, `held` (flux held in references), `whole` (total flux error), `base` (baseline error), `mjd` (per-pixel stack MJD) |
| `retired` | `id` | Merged/superseded object IDs pointing to their surviving `object` |

Example query — inspect the top 20 high-score objects and their detection counts:

```sql
SELECT o.id, o.ra, o.dec, COUNT(s.id) AS n_det, MAX(coalesce(s.total, s.score)) AS best_score
FROM objects o
JOIN sources s ON s.object = o.id
GROUP BY o.id
HAVING best_score >= 0.3
ORDER BY best_score DESC
LIMIT 20;
```

---

## Training a Custom Real/Bogus Model

The bundled model (`roman-5`) lives in [`alerts/model/`](https://github.com/boom-astro/skydiff/tree/main/alerts/model) alongside [`train.py`](https://github.com/boom-astro/skydiff/blob/main/alerts/model/train.py):

```bash
# 1. Generate synthetic transient & variable-star injection jobs
skydiff-alerts fakes images/NAME_cal.asdf 400 250 100000 > fakes.json
skydiff-alerts fakes images/NAME_cal.asdf 300 --stars > star_fakes.json

# 2. Measure without scoring
skydiff-alerts measure jobs/NAME.json packs/NAME.pack --model none

# 3. Train 400-tree GBDT + 3x63x63 cutout CNN (holding out the detectors that the bundled model has not seen)
python alerts/model/train.py jobs packs model/custom.json \
  --stars star-jobs star-packs --variables variables.txt --test 7,9,10,11,18
```

This produces `model/custom.json` (trees + threshold + feature list) and `model/custom.net` (quantized `i16` CNN weights). Pass `--model model/custom.json` to `measure`, `batch`, or `score` to deploy it.
