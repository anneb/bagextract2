mod geom;
mod gpkg;
mod parse;

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Parser;
use rayon::prelude::*;
use zip::ZipArchive;

use parse::{Filter, Kind, ParseResult};

#[derive(Parser)]
#[command(version, about = "Converteer het Kadaster BAG 2.0 extract (XML) naar een GeoPackage")]
struct Args {
    /// lvbag-extract-nl.zip, een map met de 9999XXX*.zip bestanden, of één zo'n zip
    /// (niet nodig met --download)
    input: Option<PathBuf>,
    /// download eerst het actuele extract (naar --workdir); wordt overgeslagen als het
    /// lokale bestand al even groot is
    #[arg(long, conflicts_with = "input")]
    download: bool,
    /// URL van het extract voor --download
    #[arg(long, default_value = DEFAULT_URL)]
    url: String,
    /// output GeoPackage
    #[arg(short, long, default_value = "bag.gpkg")]
    output: PathBuf,
    /// aantal parallelle parser-threads (standaard: alle cores)
    #[arg(short = 'j', long)]
    threads: Option<usize>,
    /// peildatum (YYYY-MM-DD) voor 'actueel' (standaard: datum van het extract)
    #[arg(long)]
    peildatum: Option<String>,
    /// complete kopie van de BAG: alle voorkomens en alle statussen (= --historie
    /// --niet-bestaand), met views <tabel>_actueel voor de actuele, bestaande/te bouwen objecten
    #[arg(long)]
    compleet: bool,
    /// alle voorkomens (volledige historie) opnemen i.p.v. alleen de actuele
    #[arg(long)]
    historie: bool,
    /// ook objecten met status gesloopt/ingetrokken/niet gerealiseerd/ten onrechte opgevoerd opnemen
    #[arg(long)]
    niet_bestaand: bool,
    /// geen tabel 'adres' aanmaken
    #[arg(long)]
    geen_adres: bool,
    /// gemeentenamen niet ophalen bij PDOK (tabel gemeente bevat dan alleen codes)
    #[arg(long)]
    geen_gemeentenamen: bool,
    /// compacte variant met de meest gebruikte data: zonder de tabellen verblijfsobject,
    /// nummeraanduiding en de koppeltabellen (hun inhoud staat in 'adres'); ongeveer de helft kleiner
    #[arg(long, conflicts_with_all = ["compleet", "historie", "niet_bestaand", "geen_adres"])]
    compact: bool,
    /// alleen deze objecttypen, bijv. --alleen pnd,vbo (pnd,vbo,num,opr,wpl,lig,sta,gwr)
    #[arg(long, value_delimiter = ',')]
    alleen: Vec<String>,
    /// map waarin de zips uit lvbag-extract-nl.zip worden uitgepakt
    #[arg(long, default_value = "intermediate")]
    workdir: PathBuf,
    /// bestaand outputbestand overschrijven
    #[arg(short, long)]
    force: bool,
}

const GEMEENTEN_URL: &str =
    "https://api.pdok.nl/kadaster/bestuurlijkegebieden/ogc/v1/collections/gemeentegebied/items?f=json&limit=1000";

const DEFAULT_URL: &str = "https://service.pdok.nl/kadaster/adressen/atom/v1_0/downloads/lvbag-extract-nl.zip";

struct Input {
    kind: Kind,
    path: PathBuf,
    date: String,
}

struct Job {
    kind: Kind,
    zip: usize,
    entry: usize,
    size: u64,
}

struct Msg {
    kind: Kind,
    name: String,
    result: Result<ParseResult>,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("fout: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = Args::parse();
    let start = Instant::now();
    if args.compleet {
        args.historie = true;
        args.niet_bestaand = true;
    }

    let kinds: Vec<Kind> = if args.alleen.is_empty() {
        Kind::ALL.to_vec()
    } else {
        args.alleen
            .iter()
            .map(|c| Kind::from_code(c.trim()).with_context(|| format!("onbekend objecttype '{c}'")))
            .collect::<Result<_>>()?
    };

    if args.compact {
        // compact leaves out verblijfsobject and nummeraanduiding, which is only
        // acceptable because their content is in the adres table
        let needed = [Kind::Verblijfsobject, Kind::Nummeraanduiding, Kind::OpenbareRuimte, Kind::Woonplaats];
        let missing: Vec<&str> = needed.iter().filter(|k| !kinds.contains(k)).map(|k| k.code()).collect();
        if !missing.is_empty() {
            bail!(
                "--compact vervangt verblijfsobject en nummeraanduiding door de tabel adres; voeg voor adres toe aan --alleen: {}",
                missing.join(", ").to_lowercase()
            );
        }
    }
    if args.output.exists() {
        if !args.force {
            bail!("{} bestaat al (gebruik --force om te overschrijven)", args.output.display());
        }
        std::fs::remove_file(&args.output)?;
    }

    let input = match (&args.input, args.download) {
        (Some(i), _) => i.clone(),
        (None, true) => download(&args.url, &args.workdir)?,
        (None, false) => bail!("geef een invoerbestand/-map op, of gebruik --download"),
    };
    let inputs = find_inputs(&input, &args.workdir, &kinds)?;
    if inputs.is_empty() {
        bail!("geen BAG zip-bestanden gevonden in {}", input.display());
    }
    let extract_date = inputs.iter().map(|i| i.date.clone()).max().unwrap();
    let peildatum = match &args.peildatum {
        Some(p) => {
            chrono::NaiveDate::parse_from_str(p, "%Y-%m-%d").with_context(|| format!("ongeldige peildatum '{p}'"))?;
            p.clone()
        }
        None => extract_date.clone(),
    };
    let filter = Filter { peildatum: peildatum.clone(), only_current: !args.historie, only_existing: !args.niet_bestaand };

    // build the job list: one job per XML file inside the zips
    let mut jobs = Vec::new();
    for (zi, inp) in inputs.iter().enumerate() {
        let mut za = ZipArchive::new(BufReader::new(File::open(&inp.path)?))
            .with_context(|| format!("kan {} niet openen", inp.path.display()))?;
        let mut n = 0;
        for i in 0..za.len() {
            let f = za.by_index(i)?;
            if f.name()?.to_ascii_lowercase().ends_with(".xml") {
                jobs.push(Job { kind: inp.kind, zip: zi, entry: i, size: f.size() });
                n += 1;
            }
        }
        println!("{:<20} {:>5} xml-bestanden  {}", inp.kind.name(), n, inp.path.display());
    }
    // largest files first for better load balancing
    jobs.sort_by(|a, b| b.size.cmp(&a.size));
    let total_bytes: u64 = jobs.iter().map(|j| j.size).sum();

    let threads = args.threads.unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));
    println!(
        "extract {extract_date}, peildatum {peildatum}{}{}, {} bestanden ({:.1} GB xml), {threads} threads",
        if args.historie { ", met historie" } else { ", alleen actueel" },
        if args.niet_bestaand { ", incl. niet-bestaand" } else { "" },
        jobs.len(),
        total_bytes as f64 / 1e9
    );

    // fetch gemeente names in the background while parsing
    let gemeenten_thread = (!args.geen_gemeentenamen && !args.geen_adres).then(|| std::thread::spawn(fetch_gemeenten));

    let mut writer = gpkg::GpkgWriter::create(&args.output, &kinds, &extract_date, &peildatum, args.compact)?;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?;
    let (tx, rx) = crossbeam_channel::bounded::<Msg>(threads * 2);
    let abort = AtomicBool::new(false);
    let zip_paths: Vec<PathBuf> = inputs.iter().map(|i| i.path.clone()).collect();

    let mut stats: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    let mut errors = 0usize;
    let write_result: Result<()> = std::thread::scope(|s| {
        let (jobs, zip_paths, filter, abort) = (&jobs, &zip_paths, &filter, &abort);
        s.spawn(move || {
            // One object type at a time, so each table ends up (nearly) contiguous
            // in the file. That helps HTTP range reads (GDAL /vsicurl/); the single
            // writer is the bottleneck anyway, so it costs hardly any time.
            pool.install(|| {
                for kind in Kind::ALL {
                    let kind_jobs: Vec<&Job> = jobs.iter().filter(|j| j.kind == kind).collect();
                    kind_jobs.par_iter().for_each_init(
                        HashMap::<usize, ZipArchive<BufReader<File>>>::new,
                        |archives, job| {
                            if abort.load(Ordering::Relaxed) {
                                return;
                            }
                            let (name, result) = run_job(archives, zip_paths, job, filter);
                            let _ = tx.send(Msg { kind: job.kind, name, result });
                        },
                    );
                }
            });
            drop(tx);
        });

        let mut done = 0usize;
        let mut written = 0usize;
        let mut last = Instant::now() - Duration::from_secs(10);
        for msg in rx.iter() {
            done += 1;
            match msg.result {
                Ok(r) => {
                    let e = stats.entry(msg.kind.name()).or_default();
                    e.0 += r.total;
                    e.1 += r.objs.len();
                    written += r.objs.len();
                    if let Err(err) = writer.write(msg.kind, &r.objs) {
                        abort.store(true, Ordering::Relaxed);
                        return Err(err.context(format!("schrijven van {} mislukt", msg.name)));
                    }
                }
                Err(err) => {
                    errors += 1;
                    eprintln!("\nfout in {}: {err:#}", msg.name);
                }
            }
            if last.elapsed() > Duration::from_millis(500) || done == jobs.len() {
                last = Instant::now();
                let secs = start.elapsed().as_secs_f64();
                print!(
                    "\r{done}/{} bestanden, {written} objecten geschreven, {:.0} obj/s, {:.0}s   ",
                    jobs.len(),
                    written as f64 / secs,
                    secs
                );
                let _ = std::io::stdout().flush();
            }
        }
        println!();
        Ok(())
    });
    write_result?;

    println!("parsen en schrijven klaar in {:.1}s", start.elapsed().as_secs_f64());
    for (k, (total, kept)) in &stats {
        println!("  {k:<20} {kept:>10} van {total:>10} voorkomens");
    }
    let t = Instant::now();
    let gemeenten = match gemeenten_thread.map(|t| t.join()) {
        Some(Ok(Ok(g))) => {
            println!("{} gemeentenamen opgehaald bij PDOK", g.len());
            g
        }
        Some(Ok(Err(e))) => {
            eprintln!("waarschuwing: gemeentenamen niet opgehaald ({e:#}); tabel gemeente bevat alleen codes");
            Vec::new()
        }
        Some(Err(_)) => bail!("ophalen gemeentenamen is gecrasht"),
        None => Vec::new(),
    };
    let opts = gpkg::FinishOptions {
        peildatum: peildatum.clone(),
        views: args.historie || args.niet_bestaand,
        adres: !args.geen_adres,
        gemeenten,
    };
    writer.finish(&opts, |m| {
        print!("\r{m:<70}");
        let _ = std::io::stdout().flush();
    })?;
    println!("\rindexen klaar in {:.1}s{:<50}", t.elapsed().as_secs_f64(), "");
    println!("klaar: {} in {:.1}s", args.output.display(), start.elapsed().as_secs_f64());
    if errors > 0 {
        bail!("{errors} bestand(en) konden niet worden verwerkt");
    }
    Ok(())
}

fn run_job(
    archives: &mut HashMap<usize, ZipArchive<BufReader<File>>>,
    zip_paths: &[PathBuf],
    job: &Job,
    filter: &Filter,
) -> (String, Result<ParseResult>) {
    let mut name = format!("{}#{}", zip_paths[job.zip].display(), job.entry);
    let result = (|| {
        let za = match archives.entry(job.zip) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(ZipArchive::new(BufReader::new(File::open(&zip_paths[job.zip])?))?)
            }
        };
        let mut f = za.by_index(job.entry)?;
        name = f.name()?.into_owned();
        let mut data = Vec::with_capacity(job.size as usize);
        f.read_to_end(&mut data)?;
        drop(f);
        parse::parse(job.kind, &data, filter)
    })();
    (name, result)
}

/// Current gemeenten (code, naam, provincie) from PDOK Bestuurlijke Gebieden (OGC API Features).
fn fetch_gemeenten() -> Result<Vec<gpkg::Gemeente>> {
    let agent = ureq::Agent::new_with_defaults();
    let mut url = GEMEENTEN_URL.to_string();
    let mut out = Vec::new();
    loop {
        let mut resp = agent.get(&url).header("User-Agent", "bagextract2").call().with_context(|| format!("GET {url}"))?;
        let mut body = String::new();
        resp.body_mut().as_reader().read_to_string(&mut body)?;
        let json: serde_json::Value = serde_json::from_str(&body).context("ongeldige JSON van PDOK")?;
        let feats = json["features"].as_array().context("geen features in antwoord van PDOK")?;
        for f in feats {
            let p = &f["properties"];
            let s = |k: &str| p[k].as_str().map(str::to_owned);
            if let (Some(code), Some(naam)) = (s("code"), s("naam")) {
                out.push(gpkg::Gemeente {
                    code,
                    naam,
                    provinciecode: s("ligt_in_provincie_code"),
                    provincienaam: s("ligt_in_provincie_naam"),
                });
            }
        }
        let next = json["links"].as_array().and_then(|links| {
            links.iter().find(|l| l["rel"] == "next").and_then(|l| l["href"].as_str().map(str::to_owned))
        });
        match next {
            Some(n) if !feats.is_empty() => url = n,
            _ => break,
        }
    }
    if out.is_empty() {
        bail!("geen gemeenten ontvangen");
    }
    Ok(out)
}

/// Download the extract into `workdir`, unless a file of the same size is already there.
fn download(url: &str, workdir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(workdir)?;
    let name = url.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("lvbag-extract-nl.zip");
    let target = workdir.join(name);
    let agent = ureq::Agent::new_with_defaults();
    let head = agent.head(url).header("User-Agent", "bagextract2").call().with_context(|| format!("HEAD {url}"))?;
    let remote_len = head
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if let (Some(len), Ok(meta)) = (remote_len, std::fs::metadata(&target))
        && meta.len() == len
    {
        println!("{} is al actueel ({:.2} GB), download overgeslagen", target.display(), len as f64 / 1e9);
        return Ok(target);
    }
    println!("download {url} -> {}", target.display());
    let mut resp = agent.get(url).header("User-Agent", "bagextract2").call().with_context(|| format!("GET {url}"))?;
    let total = resp.body().content_length().or(remote_len);
    let tmp = target.with_extension("part");
    let mut out = std::io::BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    let mut reader = resp.body_mut().as_reader();
    let mut buf = vec![0u8; 1 << 20];
    let (mut done, t0, mut last) = (0u64, Instant::now(), Instant::now());
    loop {
        let n = reader.read(&mut buf).context("download afgebroken")?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() > Duration::from_millis(500) {
            last = Instant::now();
            let mbs = done as f64 / 1e6 / t0.elapsed().as_secs_f64();
            match total {
                Some(t) => print!("\r{:.2}/{:.2} GB ({:.0}%), {mbs:.0} MB/s   ", done as f64 / 1e9, t as f64 / 1e9, 100.0 * done as f64 / t as f64),
                None => print!("\r{:.2} GB, {mbs:.0} MB/s   ", done as f64 / 1e9),
            }
            let _ = std::io::stdout().flush();
        }
    }
    out.flush()?;
    drop(out);
    if let Some(t) = total
        && t != done
    {
        bail!("download onvolledig: {done} van {t} bytes");
    }
    std::fs::rename(&tmp, &target)?;
    println!("\rdownload klaar: {:.2} GB in {:.0}s{:<30}", done as f64 / 1e9, t0.elapsed().as_secs_f64(), "");
    Ok(target)
}

/// Locate the per-object-type zip files. Accepts a directory, a single
/// object-type zip, or the full lvbag-extract-nl.zip (whose inner zips are
/// extracted into `workdir`).
fn find_inputs(input: &Path, workdir: &Path, kinds: &[Kind]) -> Result<Vec<Input>> {
    let mut found: Vec<Input> = Vec::new();
    let mut add = |kind: Kind, path: PathBuf, date: String| {
        if !kinds.contains(&kind) {
            return;
        }
        if let Some(prev) = found.iter_mut().find(|i| i.kind == kind) {
            // keep the most recent extract
            if date > prev.date {
                *prev = Input { kind, path, date };
            }
        } else {
            found.push(Input { kind, path, date });
        }
    };

    if input.is_dir() {
        for e in std::fs::read_dir(input)? {
            let e = e?;
            if let Some((k, d)) = e.file_name().to_str().and_then(Kind::from_filename) {
                add(k, e.path(), d);
            }
        }
    } else {
        let fname = input.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if let Some((k, d)) = Kind::from_filename(fname) {
            add(k, input.to_path_buf(), d);
        } else {
            // outer extract zip: unpack the inner zips we need
            let mut za = ZipArchive::new(BufReader::new(
                File::open(input).with_context(|| format!("kan {} niet openen", input.display()))?,
            ))?;
            std::fs::create_dir_all(workdir)?;
            for i in 0..za.len() {
                let mut f = za.by_index(i)?;
                let full = f.name()?.into_owned();
                let base = full.rsplit('/').next().unwrap_or(&full).to_owned();
                let Some((k, d)) = Kind::from_filename(&base) else { continue };
                if !kinds.contains(&k) {
                    continue;
                }
                let target = workdir.join(&base);
                let up_to_date = std::fs::metadata(&target).map(|m| m.len() == f.size()).unwrap_or(false);
                if !up_to_date {
                    println!("uitpakken {base} -> {}", workdir.display());
                    let tmp = target.with_extension("part");
                    let mut out = std::io::BufWriter::new(File::create(&tmp)?);
                    std::io::copy(&mut f, &mut out)?;
                    out.flush()?;
                    drop(out);
                    std::fs::rename(&tmp, &target)?;
                }
                add(k, target, d);
            }
        }
    }
    found.sort_by_key(|i| Kind::ALL.iter().position(|k| *k == i.kind));
    Ok(found)
}
