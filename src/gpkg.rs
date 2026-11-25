//! Minimal GeoPackage writer on top of rusqlite (no GDAL / SpatiaLite needed).

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, params};

use crate::geom::{self, SRS_RD};
use crate::parse::{Kind, Obj};

const WKT_28992: &str = r#"PROJCS["Amersfoort / RD New",GEOGCS["Amersfoort",DATUM["Amersfoort",SPHEROID["Bessel 1841",6377397.155,299.1528128,AUTHORITY["EPSG","7004"]],AUTHORITY["EPSG","6289"]],PRIMEM["Greenwich",0,AUTHORITY["EPSG","8901"]],UNIT["degree",0.0174532925199433,AUTHORITY["EPSG","9122"]],AUTHORITY["EPSG","4289"]],PROJECTION["Oblique_Stereographic"],PARAMETER["latitude_of_origin",52.1561605555556],PARAMETER["central_meridian",5.38763888888889],PARAMETER["scale_factor",0.9999079],PARAMETER["false_easting",155000],PARAMETER["false_northing",463000],UNIT["metre",1,AUTHORITY["EPSG","9001"]],AXIS["Easting",EAST],AXIS["Northing",NORTH],AUTHORITY["EPSG","28992"]]"#;

const WKT_4326: &str = r#"GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563,AUTHORITY["EPSG","7030"]],AUTHORITY["EPSG","6326"]],PRIMEM["Greenwich",0,AUTHORITY["EPSG","8901"]],UNIT["degree",0.0174532925199433,AUTHORITY["EPSG","9122"]],AXIS["Latitude",NORTH],AXIS["Longitude",EAST],AUTHORITY["EPSG","4326"]]"#;

struct TableDef {
    name: &'static str,
    /// (column, geometry type)
    geom: Option<(&'static str, &'static str)>,
    columns: &'static [(&'static str, &'static str)],
    indexes: &'static [&'static str],
    /// object kind + status column, used for the `<table>_actueel` views
    actueel: (Kind, Option<&'static str>),
}

const COMMON: [(&str, &str); 6] = [
    ("identificatie", "TEXT"),
    ("begindatumtijdvakgeldigheid", "DATE"),
    ("einddatumtijdvakgeldigheid", "DATE"),
    ("documentnummer", "TEXT"),
    ("documentdatum", "DATE"),
    ("geconstateerd", "BOOLEAN"),
];

macro_rules! cols {
    ($($c:expr => $t:expr),* $(,)?) => {
        &[COMMON[0], COMMON[1], COMMON[2], COMMON[3], COMMON[4], COMMON[5], $(($c, $t)),*]
    };
}

const TABLES: &[TableDef] = &[
    TableDef {
        name: "pand",
        geom: Some(("geovlak", "POLYGON")),
        columns: cols!["bouwjaar" => "INTEGER", "pandstatus" => "TEXT"],
        indexes: &["identificatie"],
        actueel: (Kind::Pand, Some("pandstatus")),
    },
    TableDef {
        name: "verblijfsobject",
        geom: Some(("geopunt", "POINT")),
        columns: cols![
            "hoofdadres" => "TEXT",
            "verblijfsobjectstatus" => "TEXT",
            "oppervlakteverblijfsobject" => "INTEGER",
            "gebruiksdoel" => "TEXT",
            "pandidentificatie" => "TEXT",
        ],
        indexes: &["identificatie", "hoofdadres", "pandidentificatie"],
        actueel: (Kind::Verblijfsobject, Some("verblijfsobjectstatus")),
    },
    TableDef {
        name: "verblijfsobjectgebruiksdoel",
        geom: None,
        columns: &[
            ("identificatie", "TEXT"),
            ("begindatumtijdvakgeldigheid", "DATE"),
            ("einddatumtijdvakgeldigheid", "DATE"),
            ("verblijfsobjectstatus", "TEXT"),
            ("gebruiksdoelverblijfsobject", "TEXT"),
        ],
        indexes: &["identificatie", "gebruiksdoelverblijfsobject"],
        actueel: (Kind::Verblijfsobject, Some("verblijfsobjectstatus")),
    },
    TableDef {
        name: "verblijfsobjectpand",
        geom: None,
        columns: &[
            ("identificatie", "TEXT"),
            ("begindatumtijdvakgeldigheid", "DATE"),
            ("einddatumtijdvakgeldigheid", "DATE"),
            ("verblijfsobjectstatus", "TEXT"),
            ("gerelateerdpand", "TEXT"),
        ],
        indexes: &["identificatie", "gerelateerdpand"],
        actueel: (Kind::Verblijfsobject, Some("verblijfsobjectstatus")),
    },
    TableDef {
        name: "adresseerbaarobjectnevenadres",
        geom: None,
        columns: &[
            ("identificatie", "TEXT"),
            ("begindatumtijdvakgeldigheid", "DATE"),
            ("einddatumtijdvakgeldigheid", "DATE"),
            ("typeadresseerbaarobject", "TEXT"),
            ("nevenadres", "TEXT"),
        ],
        indexes: &["identificatie", "nevenadres"],
        actueel: (Kind::Verblijfsobject, None),
    },
    TableDef {
        name: "nummeraanduiding",
        geom: None,
        columns: cols![
            "huisnummer" => "INTEGER",
            "huisletter" => "TEXT",
            "huisnummertoevoeging" => "TEXT",
            "postcode" => "TEXT",
            "nummeraanduidingstatus" => "TEXT",
            "typeadresseerbaarobject" => "TEXT",
            "gerelateerdeopenbareruimte" => "TEXT",
            "gerelateerdewoonplaats" => "TEXT",
        ],
        indexes: &["identificatie", "postcode, huisnummer", "gerelateerdeopenbareruimte"],
        actueel: (Kind::Nummeraanduiding, Some("nummeraanduidingstatus")),
    },
    TableDef {
        name: "openbareruimte",
        geom: None,
        columns: cols![
            "openbareruimtenaam" => "TEXT",
            "openbareruimtestatus" => "TEXT",
            "openbareruimtetype" => "TEXT",
            "gerelateerdewoonplaats" => "TEXT",
            "verkorteopenbareruimtenaam" => "TEXT",
        ],
        indexes: &["identificatie"],
        actueel: (Kind::OpenbareRuimte, Some("openbareruimtestatus")),
    },
    TableDef {
        name: "woonplaats",
        geom: Some(("geovlak", "MULTIPOLYGON")),
        columns: cols!["woonplaatsnaam" => "TEXT", "woonplaatsstatus" => "TEXT"],
        indexes: &["identificatie"],
        actueel: (Kind::Woonplaats, Some("woonplaatsstatus")),
    },
    TableDef {
        name: "ligplaats",
        geom: Some(("geovlak", "POLYGON")),
        columns: cols!["hoofdadres" => "TEXT", "ligplaatsstatus" => "TEXT"],
        indexes: &["identificatie", "hoofdadres"],
        actueel: (Kind::Ligplaats, Some("ligplaatsstatus")),
    },
    TableDef {
        name: "standplaats",
        geom: Some(("geovlak", "POLYGON")),
        columns: cols!["hoofdadres" => "TEXT", "standplaatsstatus" => "TEXT"],
        indexes: &["identificatie", "hoofdadres"],
        actueel: (Kind::Standplaats, Some("standplaatsstatus")),
    },
    TableDef {
        name: "gemeente_woonplaats",
        geom: None,
        columns: &[
            ("begindatumtijdvakgeldigheid", "DATE"),
            ("einddatumtijdvakgeldigheid", "DATE"),
            ("woonplaatscode", "TEXT"),
            ("gemeentecode", "TEXT"),
            ("status", "TEXT"),
        ],
        indexes: &["woonplaatscode", "gemeentecode"],
        actueel: (Kind::GemeenteWoonplaats, Some("status")),
    },
];

/// Tables that receive rows for a given BAG object kind.
fn tables_for(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Pand => &["pand"],
        Kind::Verblijfsobject => {
            &["verblijfsobject", "verblijfsobjectgebruiksdoel", "verblijfsobjectpand", "adresseerbaarobjectnevenadres"]
        }
        Kind::Nummeraanduiding => &["nummeraanduiding"],
        Kind::OpenbareRuimte => &["openbareruimte"],
        Kind::Woonplaats => &["woonplaats"],
        Kind::Ligplaats => &["ligplaats", "adresseerbaarobjectnevenadres"],
        Kind::Standplaats => &["standplaats", "adresseerbaarobjectnevenadres"],
        Kind::GemeenteWoonplaats => &["gemeente_woonplaats"],
    }
}

fn register_functions(conn: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    type Getter = fn(&geom::Envelope) -> f64;
    let getters: [(&str, Getter); 4] = [
        ("ST_MinX", |e| e.minx),
        ("ST_MaxX", |e| e.maxx),
        ("ST_MinY", |e| e.miny),
        ("ST_MaxY", |e| e.maxy),
    ];
    for (name, get) in getters {
        conn.create_scalar_function(name, 1, flags, move |ctx| {
            let v = ctx.get_raw(0);
            let Ok(blob) = v.as_blob() else { return Ok(None) };
            Ok(geom::blob_info(blob).and_then(|i| i.env).map(|e| get(&e)))
        })?;
    }
    conn.create_scalar_function("ST_IsEmpty", 1, flags, |ctx| {
        let v = ctx.get_raw(0);
        let Ok(blob) = v.as_blob() else { return Ok(None) };
        Ok(geom::blob_info(blob).map(|i| i.empty as i64))
    })?;
    // only used while building the adres table, not needed by readers
    conn.create_scalar_function("BAG_Centroid", 1, flags, |ctx| {
        let v = ctx.get_raw(0);
        let Ok(blob) = v.as_blob() else { return Ok(None) };
        Ok(geom::blob_centroid(blob))
    })?;
    Ok(())
}

pub struct FinishOptions {
    pub peildatum: String,
    /// create `<table>_actueel` views (when the tables hold more than the actual data)
    pub views: bool,
    /// create the `adres` table
    pub adres: bool,
    /// gemeenten from PDOK Bestuurlijke Gebieden: (code '0263', naam, provinciecode, provincienaam)
    pub gemeenten: Vec<Gemeente>,
}

pub struct Gemeente {
    pub code: String,
    pub naam: String,
    pub provinciecode: Option<String>,
    pub provincienaam: Option<String>,
}

/// Table `gemeente`: every gemeentecode from the BAG (gemeente_woonplaats) plus the
/// current gemeenten from PDOK, with name and provincie where known.
fn create_gemeente_table(c: &Connection, tables: &HashSet<&'static str>, gemeenten: &[Gemeente], description: &str) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE gemeente (fid INTEGER PRIMARY KEY NOT NULL, gemeentecode TEXT NOT NULL UNIQUE,
            gemeentenaam TEXT, provinciecode TEXT, provincienaam TEXT)",
    )?;
    if tables.contains("gemeente_woonplaats") {
        c.execute_batch(
            "INSERT OR IGNORE INTO gemeente (fid, gemeentecode)
             SELECT DISTINCT CAST(gemeentecode AS INTEGER), gemeentecode FROM gemeente_woonplaats WHERE gemeentecode NOT NULL",
        )?;
    }
    let mut st = c.prepare(
        "INSERT INTO gemeente (fid, gemeentecode, gemeentenaam, provinciecode, provincienaam) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(fid) DO UPDATE SET gemeentenaam = ?3, provinciecode = ?4, provincienaam = ?5",
    )?;
    for g in gemeenten {
        if let Ok(n) = g.code.parse::<i64>() {
            st.execute(params![n, g.code, g.naam, g.provinciecode, g.provincienaam])?;
        }
    }
    register_layer(
        c,
        "gemeente",
        None,
        &format!("gemeentecodes uit de BAG, namen uit PDOK Bestuurlijke Gebieden; {description}"),
    )?;
    Ok(())
}



fn sql_list(items: &[&str]) -> String {
    items.iter().map(|s| format!("'{}'", s.replace('\'', "''"))).collect::<Vec<_>>().join(", ")
}

/// SQL condition: valid on the peildatum and (when `status_col` is given)
/// status is existing or to-be-built.
fn actueel_cond(alias: &str, kind: Kind, status_col: Option<&str>, peil: &str) -> String {
    let col = |c: &str| if alias.is_empty() { format!("\"{c}\"") } else { format!("{alias}.\"{c}\"") };
    let (b, e) = (col("begindatumtijdvakgeldigheid"), col("einddatumtijdvakgeldigheid"));
    let mut s = format!("{b} <= '{peil}' AND ({e} IS NULL OR {e} > '{peil}')");
    if let Some(sc) = status_col {
        let excluded = if kind == Kind::GemeenteWoonplaats {
            vec!["voorlopig"]
        } else {
            kind.niet_bestaand_status().to_vec()
        };
        s += &format!(" AND {} NOT IN ({})", col(sc), sql_list(&excluded));
    }
    s
}

fn register_layer(c: &Connection, name: &str, geom: Option<(&str, &str)>, description: &str) -> Result<()> {
    let data_type = if geom.is_some() { "features" } else { "attributes" };
    c.execute(
        "INSERT INTO gpkg_contents (table_name, data_type, identifier, description, srs_id) VALUES (?1, ?2, ?1, ?3, ?4)",
        params![name, data_type, description, geom.map(|_| SRS_RD)],
    )?;
    if let Some((g, gt)) = geom {
        c.execute("INSERT INTO gpkg_geometry_columns VALUES (?1, ?2, ?3, ?4, 0, 0)", params![name, g, gt, SRS_RD])?;
    }
    Ok(())
}

pub struct GpkgWriter {
    conn: Connection,
    in_tx: bool,
    warned: HashSet<(Kind, String)>,
    tables: HashSet<&'static str>,
    description: String,
    /// Rows for the link tables, written after the main tables so that every
    /// table is stored contiguously in the file (better for HTTP range reads).
    pending: PendingLinks,
    /// --compact: tables only needed to build `adres`, kept in a scratch database
    work: Option<std::path::PathBuf>,
}

/// With --compact these tables go to a scratch database (attached as `work`) that is
/// deleted after `adres` has been built; they never end up in the GeoPackage.
const COMPACT_WORK: [&str; 3] = ["verblijfsobject", "nummeraanduiding", "adresseerbaarobjectnevenadres"];
/// With --compact these are not written at all (their content is in `adres`).
const COMPACT_SKIP: [&str; 2] = ["verblijfsobjectgebruiksdoel", "verblijfsobjectpand"];

/// (identificatie, begin, eind, status or type, value)
type LinkRow = (Option<String>, Option<String>, Option<String>, Option<String>, String);

#[derive(Default)]
struct PendingLinks {
    gebruiksdoel: Vec<LinkRow>,
    pand: Vec<LinkRow>,
    nevenadres: Vec<LinkRow>,
}

impl GpkgWriter {
    pub fn create(path: &Path, kinds: &[Kind], extract_date: &str, peil: &str, compact: bool) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA application_id = 1196444487; -- 'GPKG'
             PRAGMA user_version = 10400;
             PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -1000000;",
        )?;
        register_functions(&conn)?;
        conn.execute_batch(
            "CREATE TABLE gpkg_spatial_ref_sys (
                srs_name TEXT NOT NULL, srs_id INTEGER PRIMARY KEY, organization TEXT NOT NULL,
                organization_coordsys_id INTEGER NOT NULL, definition TEXT NOT NULL, description TEXT);
             CREATE TABLE gpkg_contents (
                table_name TEXT NOT NULL PRIMARY KEY, data_type TEXT NOT NULL, identifier TEXT UNIQUE,
                description TEXT DEFAULT '', last_change DATETIME NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                min_x DOUBLE, min_y DOUBLE, max_x DOUBLE, max_y DOUBLE, srs_id INTEGER,
                CONSTRAINT fk_gc_r_srs_id FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id));
             CREATE TABLE gpkg_geometry_columns (
                table_name TEXT NOT NULL, column_name TEXT NOT NULL, geometry_type_name TEXT NOT NULL,
                srs_id INTEGER NOT NULL, z TINYINT NOT NULL, m TINYINT NOT NULL,
                CONSTRAINT pk_geom_cols PRIMARY KEY (table_name, column_name),
                CONSTRAINT uk_gc_table_name UNIQUE (table_name),
                CONSTRAINT fk_gc_tn FOREIGN KEY (table_name) REFERENCES gpkg_contents(table_name),
                CONSTRAINT fk_gc_srs FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys (srs_id));
             CREATE TABLE gpkg_extensions (
                table_name TEXT, column_name TEXT, extension_name TEXT NOT NULL,
                definition TEXT NOT NULL, scope TEXT NOT NULL,
                CONSTRAINT ge_tce UNIQUE (table_name, column_name, extension_name));
             CREATE TABLE gpkg_tile_matrix_set (
                table_name TEXT NOT NULL PRIMARY KEY, srs_id INTEGER NOT NULL,
                min_x DOUBLE NOT NULL, min_y DOUBLE NOT NULL, max_x DOUBLE NOT NULL, max_y DOUBLE NOT NULL);
             CREATE TABLE gpkg_tile_matrix (
                table_name TEXT NOT NULL, zoom_level INTEGER NOT NULL, matrix_width INTEGER NOT NULL,
                matrix_height INTEGER NOT NULL, tile_width INTEGER NOT NULL, tile_height INTEGER NOT NULL,
                pixel_x_size DOUBLE NOT NULL, pixel_y_size DOUBLE NOT NULL,
                CONSTRAINT pk_ttm PRIMARY KEY (table_name, zoom_level));",
        )?;
        let srs = "INSERT INTO gpkg_spatial_ref_sys VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
        conn.execute(srs, params!["Undefined cartesian SRS", -1, "NONE", -1, "undefined", "undefined cartesian coordinate reference system"])?;
        conn.execute(srs, params!["Undefined geographic SRS", 0, "NONE", 0, "undefined", "undefined geographic coordinate reference system"])?;
        conn.execute(srs, params!["WGS 84 geodetic", 4326, "EPSG", 4326, WKT_4326, "longitude/latitude coordinates in decimal degrees on the WGS 84 spheroid"])?;
        conn.execute(srs, params!["Amersfoort / RD New", SRS_RD, "EPSG", SRS_RD, WKT_28992, ""])?;

        let mut tables = HashSet::new();
        for k in kinds {
            tables.extend(tables_for(*k).iter().copied());
        }
        let work = if compact {
            for t in COMPACT_SKIP {
                tables.remove(t);
            }
            let w = path.with_extension("compact-werk.sqlite");
            let _ = std::fs::remove_file(&w);
            conn.execute("ATTACH DATABASE ?1 AS work", params![w.to_string_lossy()])?;
            conn.execute_batch("PRAGMA work.journal_mode = OFF; PRAGMA work.synchronous = OFF;")?;
            Some(w)
        } else {
            None
        };
        let description = format!("BAG extract {extract_date}, peildatum {peil}, gemaakt met bagextract2");
        for t in TABLES.iter().filter(|t| tables.contains(t.name)) {
            let in_work = work.is_some() && COMPACT_WORK.contains(&t.name);
            let schema = if in_work { "work." } else { "" };
            let mut sql = format!("CREATE TABLE {schema}\"{}\" (fid INTEGER PRIMARY KEY NOT NULL", t.name);
            if let Some((g, gt)) = t.geom {
                sql += &format!(", \"{g}\" {gt}");
            }
            for (c, ct) in t.columns {
                sql += &format!(", \"{c}\" {ct}");
            }
            sql += ")";
            conn.execute_batch(&sql)?;
            if !in_work {
                register_layer(&conn, t.name, t.geom, &description)?;
            }
        }
        conn.execute_batch("BEGIN")?;
        Ok(GpkgWriter { conn, in_tx: true, warned: HashSet::new(), tables, description, pending: PendingLinks::default(), work })
    }

    fn check_status(&mut self, kind: Kind, status: Option<&str>) {
        if let Some(s) = status
            && !kind.known_status().contains(&s)
            && self.warned.insert((kind, s.to_owned()))
        {
            eprintln!("\nwaarschuwing: onbekende status '{s}' voor {}", kind.name());
        }
    }

    pub fn write(&mut self, kind: Kind, objs: &[Obj]) -> Result<()> {
        let c = &self.conn;
        match kind {
            Kind::Pand => {
                let mut st = c.prepare_cached(
                    "INSERT INTO pand (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, bouwjaar, pandstatus, geovlak) VALUES (?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.bouwjaar, o.status, o.geom])?;
                }
            }
            Kind::Verblijfsobject => {
                let mut st = c.prepare_cached(
                    "INSERT INTO verblijfsobject (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, hoofdadres, verblijfsobjectstatus, oppervlakteverblijfsobject, gebruiksdoel, pandidentificatie, geopunt) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    let doel = (!o.gebruiksdoel.is_empty()).then(|| o.gebruiksdoel.join(","));
                    let pand = (!o.panden.is_empty()).then(|| o.panden.join(","));
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.hoofdadres, o.status, o.oppervlakte, doel, pand, o.geom])?;
                    let link = |v: &String| (o.identificatie.clone(), o.begin.clone(), o.eind.clone(), o.status.clone(), v.clone());
                    if self.work.is_none() {
                        self.pending.gebruiksdoel.extend(o.gebruiksdoel.iter().map(link));
                        self.pending.pand.extend(o.panden.iter().map(link));
                    }
                    self.pending.nevenadres.extend(o.nevenadres.iter().map(|n| {
                        (o.identificatie.clone(), o.begin.clone(), o.eind.clone(), Some("Verblijfsobject".to_string()), n.clone())
                    }));
                }
            }
            Kind::Nummeraanduiding => {
                let mut st = c.prepare_cached(
                    "INSERT INTO nummeraanduiding (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, huisnummer, huisletter, huisnummertoevoeging, postcode, nummeraanduidingstatus, typeadresseerbaarobject, gerelateerdeopenbareruimte, gerelateerdewoonplaats) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.huisnummer, o.huisletter, o.huisnummertoevoeging, o.postcode, o.status, o.type_ao, o.opr_ref, o.wpl_ref])?;
                }
            }
            Kind::OpenbareRuimte => {
                let mut st = c.prepare_cached(
                    "INSERT INTO openbareruimte (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, openbareruimtenaam, openbareruimtestatus, openbareruimtetype, gerelateerdewoonplaats, verkorteopenbareruimtenaam) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.naam, o.status, o.opr_type, o.wpl_ref, o.verkorte_naam])?;
                }
            }
            Kind::Woonplaats => {
                let mut st = c.prepare_cached(
                    "INSERT INTO woonplaats (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, woonplaatsnaam, woonplaatsstatus, geovlak) VALUES (?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.naam, o.status, o.geom])?;
                }
            }
            Kind::Ligplaats | Kind::Standplaats => {
                let (table, label) = if kind == Kind::Ligplaats {
                    ("ligplaats", "Ligplaats")
                } else {
                    ("standplaats", "Standplaats")
                };
                let mut st = c.prepare_cached(&format!(
                    "INSERT INTO {table} (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, hoofdadres, {table}status, geovlak) VALUES (?,?,?,?,?,?,?,?,?)"
                ))?;
                for o in objs {
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.hoofdadres, o.status, o.geom])?;
                    for n in &o.nevenadres {
                        self.pending.nevenadres.push((o.identificatie.clone(), o.begin.clone(), o.eind.clone(), Some(label.to_string()), n.clone()));
                    }
                }
            }
            Kind::GemeenteWoonplaats => {
                let mut st = c.prepare_cached(
                    "INSERT INTO gemeente_woonplaats (begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, woonplaatscode, gemeentecode, status) VALUES (?,?,?,?,?)",
                )?;
                for o in objs {
                    st.execute(params![o.begin, o.eind, o.woonplaatscode, o.gemeentecode, o.status])?;
                }
            }
        }
        for o in objs {
            self.check_status(kind, o.status.as_deref());
        }
        Ok(())
    }

    /// Commit data, build attribute indexes, spatial (R-tree) indexes, extents,
    /// optionally the `_actueel` views and the `adres` table.
    pub fn finish(mut self, opts: &FinishOptions, log: impl Fn(&str)) -> Result<()> {
        if self.in_tx {
            self.write_pending(&log)?;
            self.conn.execute_batch("COMMIT")?;
            self.in_tx = false;
        }
        let c = &self.conn;
        let present: Vec<&TableDef> = TABLES.iter().filter(|t| self.tables.contains(t.name)).collect();
        for t in &present {
            if self.work.is_some() && COMPACT_WORK.contains(&t.name) {
                // scratch table: only the identificatie index that building `adres` needs
                create_index(c, &format!("work.{}", t.name), 0, t.indexes[0])?;
                continue;
            }
            for (i, col) in t.indexes.iter().enumerate() {
                log(&format!("index {}({col})", t.name));
                create_index(c, t.name, i, col)?;
            }
            if let Some((g, _)) = t.geom {
                log(&format!("ruimtelijke index {}({g})", t.name));
                create_rtree(c, t.name, g)?;
            }
        }
        let peil = opts.peildatum.as_str();
        if opts.views {
            log("views *_actueel");
            for t in &present {
                let (kind, status_col) = t.actueel;
                let mut cond = actueel_cond("", kind, status_col, peil);
                if t.name == "adresseerbaarobjectnevenadres" {
                    // only nevenadressen of actual, existing objects
                    let parents: Vec<String> = [
                        ("verblijfsobject", Kind::Verblijfsobject, "verblijfsobjectstatus"),
                        ("ligplaats", Kind::Ligplaats, "ligplaatsstatus"),
                        ("standplaats", Kind::Standplaats, "standplaatsstatus"),
                    ]
                    .iter()
                    .filter(|(p, _, _)| self.tables.contains(p))
                    .map(|(p, k, sc)| format!("SELECT identificatie FROM \"{p}\" WHERE {}", actueel_cond("", *k, Some(sc), peil)))
                    .collect();
                    cond += &format!(" AND identificatie IN ({})", parents.join(" UNION ALL "));
                }
                let v = format!("{}_actueel", t.name);
                c.execute_batch(&format!("CREATE VIEW \"{v}\" AS SELECT * FROM \"{}\" WHERE {cond}", t.name))?;
                register_layer(c, &v, t.geom, &format!("{} actueel en bestaand/te bouwen op {peil}; {}", t.name, self.description))?;
            }
        }
        if opts.adres {
            let needed = ["verblijfsobject", "nummeraanduiding", "openbareruimte", "woonplaats"];
            if needed.iter().all(|t| self.tables.contains(t)) {
                log("tabel gemeente");
                create_gemeente_table(c, &self.tables, &opts.gemeenten, &self.description)?;
                log("tabel adres");
                build_adres(c, &self.tables, peil, &self.description)?;
                for (i, col) in ["postcode, huisnummer", "nummeraanduiding", "adresseerbaarobject", "pandidentificatie"]
                    .iter()
                    .enumerate()
                {
                    log(&format!("index adres({col})"));
                    create_index(c, "adres", i, col)?;
                }
                log("ruimtelijke index adres(geopunt)");
                create_rtree(c, "adres", "geopunt")?;
            } else {
                eprintln!("\ntabel adres overgeslagen: vereist {}", needed.join(", "));
            }
        }
        if let Some(w) = &self.work {
            c.execute_batch("DETACH DATABASE work")?;
            std::fs::remove_file(w)?;
        }
        // Views get the extent of their table. Without it, some readers (gdal3.js in the
        // browser) compute it by reading every geometry: 7.9 GB for bag.gpkg.
        c.execute_batch(
            "UPDATE gpkg_contents AS v SET (min_x, min_y, max_x, max_y) =
                (SELECT t.min_x, t.min_y, t.max_x, t.max_y FROM gpkg_contents t
                 WHERE t.table_name = CASE WHEN v.table_name LIKE '%\\_actueel' ESCAPE '\\'
                                           THEN substr(v.table_name, 1, length(v.table_name) - 8)
                                           ELSE NULL END)
             WHERE v.data_type = 'features' AND v.min_x IS NULL",
        )?;
        log("aantallen (gpkg_ogr_contents)");
        write_feature_counts(c)?;
        log("analyze");
        c.execute_batch("ANALYZE")?;
        Ok(())
    }
}

impl GpkgWriter {
    fn write_pending(&mut self, log: &impl Fn(&str)) -> Result<()> {
        let p = std::mem::take(&mut self.pending);
        let c = &self.conn;
        for (table, cols, rows) in [
            ("verblijfsobjectgebruiksdoel", "verblijfsobjectstatus, gebruiksdoelverblijfsobject", &p.gebruiksdoel),
            ("verblijfsobjectpand", "verblijfsobjectstatus, gerelateerdpand", &p.pand),
            ("adresseerbaarobjectnevenadres", "typeadresseerbaarobject, nevenadres", &p.nevenadres),
        ] {
            if rows.is_empty() || !self.tables.contains(table) {
                continue;
            }
            log(&format!("koppeltabel {table}"));
            let mut st = c.prepare(&format!(
                "INSERT INTO {table} (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, {cols}) VALUES (?,?,?,?,?)"
            ))?;
            for (id, b, e, s, v) in rows {
                st.execute(params![id, b, e, s, v])?;
            }
        }
        Ok(())
    }
}

/// GDAL's `gpkg_ogr_contents` with the feature count of every table and view, plus the
/// triggers GDAL uses to keep the counts of tables up to date. Readers then do not
/// have to count (a full scan) or estimate.
fn write_feature_counts(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE gpkg_ogr_contents (table_name TEXT NOT NULL PRIMARY KEY, feature_count INTEGER DEFAULT NULL)",
    )?;
    let layers: Vec<(String, bool)> = {
        let mut st = c.prepare(
            "SELECT g.table_name, m.type = 'table' FROM gpkg_contents g JOIN sqlite_master m ON m.name = g.table_name",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    for (name, is_table) in layers {
        let n: i64 = c.query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |r| r.get(0))?;
        c.execute("INSERT INTO gpkg_ogr_contents VALUES (?, ?)", params![name, n])?;
        if is_table {
            let esc = name.replace('\'', "''");
            c.execute_batch(&format!(
                "CREATE TRIGGER \"trigger_insert_feature_count_{name}\" AFTER INSERT ON \"{name}\"
                 BEGIN UPDATE gpkg_ogr_contents SET feature_count = feature_count + 1 WHERE lower(table_name) = lower('{esc}'); END;
                 CREATE TRIGGER \"trigger_delete_feature_count_{name}\" AFTER DELETE ON \"{name}\"
                 BEGIN UPDATE gpkg_ogr_contents SET feature_count = feature_count - 1 WHERE lower(table_name) = lower('{esc}'); END;"
            ))?;
        }
    }
    Ok(())
}

/// `table` may carry a schema prefix ("work.nummeraanduiding").
fn create_index(c: &Connection, table: &str, i: usize, col: &str) -> Result<()> {
    let (schema, name) = match table.split_once('.') {
        Some((s, n)) => (format!("{s}."), n),
        None => (String::new(), table),
    };
    let cols = col.split(',').map(|c| format!("\"{}\"", c.trim())).collect::<Vec<_>>().join(",");
    c.execute_batch(&format!("CREATE INDEX {schema}\"{name}_idx{i}\" ON \"{name}\" ({cols})"))?;
    Ok(())
}

/// Materialised address table: every actual (hoofd- and neven)adres of an
/// existing / to-be-built verblijfsobject, ligplaats or standplaats, with a point.
fn build_adres(c: &Connection, tables: &HashSet<&'static str>, peil: &str, description: &str) -> Result<()> {
    let mut ao = vec![format!(
        "SELECT identificatie, 'Verblijfsobject' AS typeao, hoofdadres, verblijfsobjectstatus AS status, gebruiksdoel, \
         oppervlakteverblijfsobject AS oppervlakte, pandidentificatie, geopunt AS geom FROM verblijfsobject WHERE {}",
        actueel_cond("", Kind::Verblijfsobject, Some("verblijfsobjectstatus"), peil)
    )];
    for (t, k, label) in [("ligplaats", Kind::Ligplaats, "Ligplaats"), ("standplaats", Kind::Standplaats, "Standplaats")] {
        if tables.contains(t) {
            ao.push(format!(
                "SELECT identificatie, '{label}', hoofdadres, {t}status, NULL, NULL, NULL, BAG_Centroid(geovlak) FROM {t} WHERE {}",
                actueel_cond("", k, Some(&format!("{t}status")), peil)
            ));
        }
    }
    let wpl_ref = "coalesce(n.gerelateerdewoonplaats, o.gerelateerdewoonplaats)";
    let (gwr_col, gwr_join) = if tables.contains("gemeente_woonplaats") {
        (
            "g.gemeentecode",
            format!(
                "LEFT JOIN gemeente_woonplaats g ON g.woonplaatscode = {wpl_ref} AND {}",
                actueel_cond("g", Kind::GemeenteWoonplaats, Some("status"), peil)
            ),
        )
    } else {
        ("NULL", String::new())
    };
    c.execute_batch(&format!(
        "CREATE TABLE adres (fid INTEGER PRIMARY KEY NOT NULL, geopunt POINT, nummeraanduiding TEXT,
            adresseerbaarobject TEXT, typeadresseerbaarobject TEXT, ishoofdadres BOOLEAN,
            openbareruimtenaam TEXT, verkorteopenbareruimtenaam TEXT, huisnummer INTEGER, huisletter TEXT,
            huisnummertoevoeging TEXT, postcode TEXT, woonplaatsnaam TEXT, woonplaatscode TEXT, gemeentecode TEXT,
            gemeentenaam TEXT, provincienaam TEXT, adresseerbaarobjectstatus TEXT, gebruiksdoel TEXT, oppervlakte INTEGER, pandidentificatie TEXT);
         CREATE TEMP TABLE ao AS {ao};
         CREATE INDEX temp.ao_idx ON ao (identificatie);
         BEGIN;
         INSERT INTO adres (geopunt, nummeraanduiding, adresseerbaarobject, typeadresseerbaarobject, ishoofdadres,
            openbareruimtenaam, verkorteopenbareruimtenaam, huisnummer, huisletter, huisnummertoevoeging, postcode,
            woonplaatsnaam, woonplaatscode, gemeentecode, gemeentenaam, provincienaam, adresseerbaarobjectstatus, gebruiksdoel,
            oppervlakte, pandidentificatie)
         SELECT ao.geom, n.identificatie, ao.identificatie, ao.typeao, a.hoofd,
            o.openbareruimtenaam, o.verkorteopenbareruimtenaam, n.huisnummer, n.huisletter, n.huisnummertoevoeging, n.postcode,
            w.woonplaatsnaam, {wpl_ref}, {gwr_col}, gm.gemeentenaam, gm.provincienaam, ao.status, ao.gebruiksdoel, ao.oppervlakte, ao.pandidentificatie
         FROM (SELECT identificatie, hoofdadres AS num, 1 AS hoofd FROM ao
               UNION ALL
               SELECT ne.identificatie, ne.nevenadres, 0 FROM adresseerbaarobjectnevenadres ne WHERE {ne_cond}) a
         JOIN ao ON ao.identificatie = a.identificatie
         JOIN nummeraanduiding n ON n.identificatie = a.num AND {num_cond}
         LEFT JOIN openbareruimte o ON o.identificatie = n.gerelateerdeopenbareruimte AND {opr_cond}
         LEFT JOIN woonplaats w ON w.identificatie = {wpl_ref} AND {wpl_cond}
         {gwr_join}
         LEFT JOIN gemeente gm ON gm.gemeentecode = {gwr_col};
         COMMIT;
         DROP TABLE temp.ao;",
        ao = ao.join(" UNION ALL "),
        ne_cond = actueel_cond("ne", Kind::Verblijfsobject, None, peil),
        num_cond = actueel_cond("n", Kind::Nummeraanduiding, Some("nummeraanduidingstatus"), peil),
        opr_cond = actueel_cond("o", Kind::OpenbareRuimte, Some("openbareruimtestatus"), peil),
        wpl_cond = actueel_cond("w", Kind::Woonplaats, Some("woonplaatsstatus"), peil),
    ))?;
    register_layer(
        c,
        "adres",
        Some(("geopunt", "POINT")),
        &format!("hoofd- en nevenadressen van bestaande/te bouwen objecten op {peil}; {description}"),
    )?;
    Ok(())
}

fn create_rtree(c: &Connection, t: &str, g: &str) -> Result<()> {
    let r = format!("rtree_{t}_{g}");
    c.execute_batch(&format!(
        "BEGIN;
         CREATE VIRTUAL TABLE \"{r}\" USING rtree(id, minx, maxx, miny, maxy);
         INSERT INTO \"{r}\" SELECT fid, ST_MinX(\"{g}\"), ST_MaxX(\"{g}\"), ST_MinY(\"{g}\"), ST_MaxY(\"{g}\")
            FROM \"{t}\" WHERE \"{g}\" NOT NULL AND NOT ST_IsEmpty(\"{g}\");
         CREATE TRIGGER \"{r}_insert\" AFTER INSERT ON \"{t}\" WHEN (new.\"{g}\" NOT NULL AND NOT ST_IsEmpty(NEW.\"{g}\"))
         BEGIN INSERT OR REPLACE INTO \"{r}\" VALUES (NEW.fid, ST_MinX(NEW.\"{g}\"), ST_MaxX(NEW.\"{g}\"), ST_MinY(NEW.\"{g}\"), ST_MaxY(NEW.\"{g}\")); END;
         CREATE TRIGGER \"{r}_update1\" AFTER UPDATE OF \"{g}\" ON \"{t}\" WHEN OLD.fid = NEW.fid AND (NEW.\"{g}\" NOTNULL AND NOT ST_IsEmpty(NEW.\"{g}\"))
         BEGIN INSERT OR REPLACE INTO \"{r}\" VALUES (NEW.fid, ST_MinX(NEW.\"{g}\"), ST_MaxX(NEW.\"{g}\"), ST_MinY(NEW.\"{g}\"), ST_MaxY(NEW.\"{g}\")); END;
         CREATE TRIGGER \"{r}_update2\" AFTER UPDATE OF \"{g}\" ON \"{t}\" WHEN OLD.fid = NEW.fid AND (NEW.\"{g}\" ISNULL OR ST_IsEmpty(NEW.\"{g}\"))
         BEGIN DELETE FROM \"{r}\" WHERE id = OLD.fid; END;
         CREATE TRIGGER \"{r}_update3\" AFTER UPDATE ON \"{t}\" WHEN OLD.fid != NEW.fid AND (NEW.\"{g}\" NOTNULL AND NOT ST_IsEmpty(NEW.\"{g}\"))
         BEGIN DELETE FROM \"{r}\" WHERE id = OLD.fid; INSERT OR REPLACE INTO \"{r}\" VALUES (NEW.fid, ST_MinX(NEW.\"{g}\"), ST_MaxX(NEW.\"{g}\"), ST_MinY(NEW.\"{g}\"), ST_MaxY(NEW.\"{g}\")); END;
         CREATE TRIGGER \"{r}_update4\" AFTER UPDATE ON \"{t}\" WHEN OLD.fid != NEW.fid AND (NEW.\"{g}\" ISNULL OR ST_IsEmpty(NEW.\"{g}\"))
         BEGIN DELETE FROM \"{r}\" WHERE id IN (OLD.fid, NEW.fid); END;
         CREATE TRIGGER \"{r}_delete\" AFTER DELETE ON \"{t}\" WHEN old.\"{g}\" NOT NULL
         BEGIN DELETE FROM \"{r}\" WHERE id = OLD.fid; END;
         INSERT INTO gpkg_extensions VALUES ('{t}', '{g}', 'gpkg_rtree_index', 'http://www.geopackage.org/spec120/#extension_rtree', 'write-only');
         UPDATE gpkg_contents SET (min_x, max_x, min_y, max_y) = (SELECT min(minx), max(maxx), min(miny), max(maxy) FROM \"{r}\") WHERE table_name = '{t}';
         COMMIT;"
    ))?;
    Ok(())
}
