# Alert Schema, Kafka Wire Format & BOOM Integration

`skydiff-alerts` writes alerts in **RAPID v00.10 Avro format** ([`alerts/schema/`](https://github.com/boom-astro/skydiff/tree/main/alerts/schema)) so any broker or downstream consumer that parses RAPID alerts can ingest them directly. [BOOM](https://github.com/boom-astro/boom) reads those of all four telescopes, of single images and of stacks, since version 1.35.0.

---

## Wire Format & Schema Numbers

### Kafka Messages (`--kafka`)
Each alert is published as a single Confluent-style Schema Registry framed Avro message:

```
Byte 0        : 0x00 (magic byte)
Bytes 1..=4   : Big-endian u32 schema ID
Bytes 5..     : Raw Avro datum (no embedded schema header)
```

| Stream | Schema ID | Default Topic | Notes |
|---|---|---|---|
| **Single-image Roman alerts** | `10` | `roman_alerts` | Identical wire framing to RAPID v00.10 |
| **Single-image JWST alerts** | `10` | `jwst_alerts` | Same schema; Roman-only fields are `null` |
| **Single-image ZTF alerts** | `10` | `ztf_alerts` | As JWST's: `program` is the field, `detector` is `4 × (CCD − 1) + quadrant`, `observation` is the night, `visit` the fraction of the day in the file name, `band` is `ZTF_g`, `ZTF_r` or `ZTF_i`, and `programCategory` tells who may see the alert: `1` for everyone, `2` for ZTF's partners, `3` for Caltech, `null` if the image does not tell |
| **Single-image DECam alerts** | `10` | `decam_alerts` | As JWST's: `program` is the number of the proposal, `detector` is `CCDNUM`, `observation` is the date (UTC), `visit` the time as `HHMMSS`, and `band` is `g`, `r`, `i` or `z` |
| **Stacked alerts (`--stacks`)** | `1000010` | *(use a dedicated `--topic`)* | Adds top-level `stack` record (`skydiff.v01.stack`) |

- **Kafka partition key**: `objectId` (decimal ASCII string), guaranteeing all alerts for a given astronomical object arrive in order within a partition.
- **Delivery semantics**: An alert is marked `sent` in `store.sqlite` only after Kafka acknowledges it. If a run is interrupted between broker commit and SQLite update, an alert may be re-sent with the same `diaSourceId` (idempotent on `diaSourceId`).

### Disk Output Formats
- **Default (`alerts STORE FOLDER`)**: One Avro Object Container File (with embedded schema, Deflate-compressed) per image under `FOLDER/`.
- **Per-alert BOOM layout (`--each`)**: Writes one raw Kafka-framed `.avro` message per alert into daily UTC subdirectories:
  ```
  FOLDER/YYYYMMDD/<diaSourceId>.avro
  ```
  For stacked alerts, `YYYYMMDD` uses each detection's own `source.mjd` (mean MJD of the images covering that pixel), not the global stack midpoint.

---

## Top-Level Alert Record (`rapid.v00_10.alert`)

| Field | Type | Description |
|---|---|---|
| `schemaVersion` | `string` | `"00.10"` |
| `pipelineVersion` | `string` | `"skydiff-alerts <version>"` |
| `timeProcessedMjd` | `double` | UTC MJD when the alert packet was assembled |
| `diaSourceId` | `long` | Unique detection ID (starts at `8_000_000_000_000_000` to avoid colliding with RAPID IDs) |
| `diaSource` | `diaSource` | Triggering detection record |
| `prvDiaSources` | `array<diaSource>` | Previous detections of the same object (≥200 recent + all since last sent alert, capped at 4000) |
| `diaObject` | `diaObject` | Summary object record with light-curve statistics |
| `prvDiaForcedSources` | `array<diaForcedSource>?` | Forced photometry history at the object position in all earlier images |
| `refStarMatches` | `array<refMatch>?` | Up to 3 nearest stars within 5″ from the image's own deep reference stack (`classStar` from core concentration) |
| `refGalaxyMatches` | `array<refMatch>?` | Up to 3 nearest galaxies within 5″ from the image's own reference stack |
| `ssMatches`, `nedMatches`, `lvsMatches`, `gaiaMatches` | `null` | External catalog cross-matches are left `null` (brokers perform their own cross-matching) |
| `cutoutDifference` | `bytes?` | `63 × 63` RICE-compressed FITS cutout of the difference image (HDU 1) |
| `cutoutScience` | `bytes?` | `63 × 63` RICE-compressed FITS cutout of the science image (`null` for `--stacks`) |
| `cutoutReference` | `bytes?` | `63 × 63` RICE-compressed FITS cutout of the reference scene (`null` for `--stacks`) |
| `stack` *(schema `1000010` only)* | `skydiff.v01.stack` | Stack provenance, cadence, persistence, and reference-flaw diagnostics (see below) |

---

## Units, Flux Conventions & Differences from RAPID

- **Fluxes**: All fluxes (`psfFlux`, `apFlux`, `refFlux`, `diaForcedSource.psfFlux`) are in **nanojanskys** (AB zero point = `31.4`).
- **Total vs. difference flux**:
    - `psfFlux` is the **total flux of the object** relative to before its first detection (i.e., difference flux plus any flux the object contributed to the references, recovered via `.pack` reference weights).
    - `refFlux` is the flux in the references without the object's own part.
    - `refMayContainObject` is `true` only when a reference is newer than the object's first detection *and* its contribution could not be recovered.
- **Solar system candidates**: `isSSCandidate` is `true` when multiple exposures from the same night show consistent linear motion (RAPID sets this only for known cataloged objects).
- **Shape & aperture metrics**: `sharpness`, `roundness1`, and `roundness2` follow DAOFIND (`FWHM = 2.0 px`); aperture flux uses a `3 px` diameter normalized to total PSF flux.
- **ID numbering**: Object, source, and image IDs start at `8_000_000_000_000_000` (fits safely in IEEE-754 `double` / JSON while staying disjoint from RAPID). Sharded linking (`--part N`, `0..=1999`) offsets each shard by `N × 1_000_000_000`.

---

## Roman vs. JWST vs. Stacked Alerts

| Field / Section | Roman Single-Image | JWST NIRCam (`--telescope jwst`) | Roman Stack (`--stacks`) |
|---|---|---|---|
| `detector` | `1..=18` (WFI01–WFI18) | `1..=5` (NRCA1–4, NRCALONG), `6..=10` (NRCB1–4, NRCBLONG) | `0` |
| `band` | `F062`..`F213` | NIRCam filter (e.g. `F115W`, `F162M`) | `F062`..`F213` |
| `observationId` | Roman file stem | Full JWST exposure stem (`jw..._nrcb4`) | Stack pack name |
| `program`, `observation`, `visit`, `exposure` | Parsed from name | Parsed from name | `null` |
| `plan`, `pass`, `segment`, `survey`, `programCategory` | Populated from Roman name + `programs.tsv` | `null` | `null` |
| `diaObject` per-band stats | Populated for Roman's 8 bands | Empty (schema defines Roman's 8 bands) | Populated for Roman's 8 bands |
| `midpointMjd` (`diaSource`, `diaObject`, `prvDiaForcedSources`) | Exposure midpoint MJD | Exposure midpoint MJD | **Per-place inverse-variance-weighted mean MJD** of images covering that pixel |
| Cutouts | Difference, Science, Reference | Difference, Science, Reference | Difference only (`cutoutScience`/`cutoutReference` are `null`) |

---

## Stack Record (`skydiff.v01.stack`, Schema `1000010`)

Attached to every alert emitted with `--stacks` (field names aligned with Argus where equivalent):

| Field | Type | Meaning |
|---|---|---|
| `alertCadence` | `int` | Nominal stack window length in seconds (constant per topic) |
| `obsStartMjd`, `obsEndMjd` | `double` | Start of first and end of last image in the stack (UTC MJD) |
| `obsWeightedMidpointMjd` | `double` | Weighted mean MJD of the images covering the detection |
| `integrationTime` | `float` | Combined exposure time of all images in the stack (seconds) |
| `nImages` | `int` | Number of images covering this detection's position |
| `images` | `array<string>` | Names of all images in the stack |
| `chi2` | `float` | Reduced $\chi^2$ of per-image fluxes around their mean |
| `strongestShare`, `strongestSnr` | `float` | Largest flux share and SNR contributed by a single image |
| `nPlaces` | `int` | Distinct detector-pixel positions across the stack (low values flag fixed detector defects) |
| `restSnr` | `float` | Minimum SNR remaining when dropping all images at any single detector position |
| `misfit`, `major`, `minor` | `float` | PSF fit residual and major/minor axis widths relative to a point source |
| `sourceNoiseShare` | `float` | Fraction of variance coming from underlying bright sources |
| `skyScatter` | `float` | Empirical blank-sky scatter divided by nominal image errors |
| `refDiffFlux`, `refDiffFluxErr` | `float?` | Flux and error at the same sky position in the differences of the references themselves (a flaw in a reference appears with the opposite sign); for ZTF, from images taken long before |
