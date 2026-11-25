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

// --- coded values (GeoPackage schema extension / GDAL "field domains") --------

const GEBRUIKSDOEL: &[&str] = &[
    "woonfunctie",
    "bijeenkomstfunctie",
    "celfunctie",
    "gezondheidszorgfunctie",
    "industriefunctie",
    "kantoorfunctie",
    "logiesfunctie",
    "onderwijsfunctie",
    "sportfunctie",
    "winkelfunctie",
    "overige gebruiksfunctie",
];
const OPENBARERUIMTETYPE: &[&str] =
    &["Weg", "Water", "Spoorbaan", "Terrein", "Kunstwerk", "Landschappelijk gebied", "Administratief gebied"];
const TYPEADRESSEERBAAROBJECT: &[&str] = &["Verblijfsobject", "Standplaats", "Ligplaats"];

/// In the adres table the status of verblijfsobject, ligplaats and standplaats
/// share one column: ligplaats codes get +100, standplaats codes +200.
const ADRES_STATUS_OFFSET: [(Kind, i64); 3] =
    [(Kind::Verblijfsobject, 0), (Kind::Ligplaats, 100), (Kind::Standplaats, 200)];

fn status_domain(kind: Kind) -> &'static str {
    match kind {
        Kind::Pand => "pandstatus",
        Kind::Verblijfsobject => "verblijfsobjectstatus",
        Kind::Nummeraanduiding => "nummeraanduidingstatus",
        Kind::OpenbareRuimte => "openbareruimtestatus",
        Kind::Woonplaats => "woonplaatsstatus",
        Kind::Ligplaats => "ligplaatsstatus",
        Kind::Standplaats => "standplaatsstatus",
        Kind::GemeenteWoonplaats => "gemeentewoonplaatsstatus",
    }
}

/// Value lists of all domains. Codes are position + 1. Values that are not
/// known beforehand get the next free code (and a warning).
struct Domains {
    list: Vec<(&'static str, Vec<String>)>,
}

impl Domains {
    fn new() -> Self {
        let mut list: Vec<(&'static str, Vec<String>)> = Kind::ALL
            .iter()
            .map(|k| (status_domain(*k), k.known_status().iter().map(|s| s.to_string()).collect()))
            .collect();
        for (name, values) in [
            ("gebruiksdoel", GEBRUIKSDOEL),
            ("openbareruimtetype", OPENBARERUIMTETYPE),
            ("typeadresseerbaarobject", TYPEADRESSEERBAAROBJECT),
        ] {
            list.push((name, values.iter().map(|s| s.to_string()).collect()));
        }
        Domains { list }
    }

    fn code(&mut self, domain: &str, value: Option<&str>) -> Option<i64> {
        let value = value?;
        let values = &mut self.list.iter_mut().find(|(n, _)| *n == domain).expect("unknown domain").1;
        if let Some(i) = values.iter().position(|v| v == value) {
            return Some(i as i64 + 1);
        }
        eprintln!("\nwaarschuwing: onbekende waarde '{value}' voor {domain}, krijgt code {}", values.len() + 1);
        values.push(value.to_owned());
        Some(values.len() as i64)
    }

    /// (code, description) pairs, including the combined adres status domain.
    fn entries(&self) -> Vec<(&'static str, i64, String)> {
        let mut out = Vec::new();
        for (name, values) in &self.list {
            for (i, v) in values.iter().enumerate() {
                out.push((*name, i as i64 + 1, v.clone()));
            }
        }
        for (kind, offset) in ADRES_STATUS_OFFSET {
            let values = &self.list.iter().find(|(n, _)| *n == status_domain(kind)).unwrap().1;
            for (i, v) in values.iter().enumerate() {
                out.push(("adresseerbaarobjectstatus", offset + i as i64 + 1, v.clone()));
            }
        }
        out
    }
}

/// Code of a value that is known at compile time (used in SQL conditions).
fn static_code(values: &[&str], v: &str) -> i64 {
    values.iter().position(|x| *x == v).expect("value not in list") as i64 + 1
}

fn typeao_code(label: &str) -> i64 {
    static_code(TYPEADRESSEERBAAROBJECT, label)
}

// --- table definitions ---------------------------------------------------------

/// How the `<table>_actueel` view selects rows.
#[derive(Clone, Copy)]
enum Actueel {
    /// own begin/eind dates and status column
    Own(Kind, &'static str),
    /// rows of a verblijfsobject (via verblijfsobjectfid)
    VboChild,
    /// nevenadres rows of verblijfsobject/ligplaats/standplaats (via objectfid)
    Nevenadres,
}

struct TableDef {
    name: &'static str,
    /// (column, geometry type)
    geom: Option<(&'static str, &'static str)>,
    columns: &'static [(&'static str, &'static str)],
    indexes: &'static [&'static str],
    /// (column, domain)
    domains: &'static [(&'static str, &'static str)],
    actueel: Actueel,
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
        columns: cols!["bouwjaar" => "INTEGER", "pandstatus" => "INTEGER"],
        indexes: &["identificatie"],
        domains: &[("pandstatus", "pandstatus")],
        actueel: Actueel::Own(Kind::Pand, "pandstatus"),
    },
    TableDef {
        name: "verblijfsobject",
        geom: Some(("geopunt", "POINT")),
        columns: cols![
            "hoofdadres" => "TEXT",
            "verblijfsobjectstatus" => "INTEGER",
            "oppervlakteverblijfsobject" => "INTEGER",
            "gebruiksdoel" => "TEXT",
            "pandidentificatie" => "TEXT",
        ],
        indexes: &["identificatie", "hoofdadres", "pandidentificatie"],
        domains: &[("verblijfsobjectstatus", "verblijfsobjectstatus")],
        actueel: Actueel::Own(Kind::Verblijfsobject, "verblijfsobjectstatus"),
    },
    TableDef {
        name: "verblijfsobjectgebruiksdoel",
        geom: None,
        columns: &[("verblijfsobjectfid", "INTEGER"), ("gebruiksdoel", "INTEGER")],
        indexes: &["verblijfsobjectfid", "gebruiksdoel"],
        domains: &[("gebruiksdoel", "gebruiksdoel")],
        actueel: Actueel::VboChild,
    },
    TableDef {
        name: "verblijfsobjectpand",
        geom: None,
        columns: &[("verblijfsobjectfid", "INTEGER"), ("gerelateerdpand", "TEXT")],
        indexes: &["verblijfsobjectfid", "gerelateerdpand"],
        domains: &[],
        actueel: Actueel::VboChild,
    },
    TableDef {
        name: "adresseerbaarobjectnevenadres",
        geom: None,
        columns: &[
            ("typeadresseerbaarobject", "INTEGER"),
            ("objectfid", "INTEGER"),
            ("identificatie", "TEXT"),
            ("nevenadres", "TEXT"),
        ],
        indexes: &["typeadresseerbaarobject, objectfid", "identificatie", "nevenadres"],
        domains: &[("typeadresseerbaarobject", "typeadresseerbaarobject")],
        actueel: Actueel::Nevenadres,
    },
    TableDef {
        name: "nummeraanduiding",
        geom: None,
        columns: cols![
            "huisnummer" => "INTEGER",
            "huisletter" => "TEXT",
            "huisnummertoevoeging" => "TEXT",
            "postcode" => "TEXT",
            "nummeraanduidingstatus" => "INTEGER",
            "typeadresseerbaarobject" => "INTEGER",
            "gerelateerdeopenbareruimte" => "TEXT",
            "gerelateerdewoonplaats" => "TEXT",
        ],
        indexes: &["identificatie", "postcode, huisnummer", "gerelateerdeopenbareruimte"],
        domains: &[
            ("nummeraanduidingstatus", "nummeraanduidingstatus"),
            ("typeadresseerbaarobject", "typeadresseerbaarobject"),
        ],
        actueel: Actueel::Own(Kind::Nummeraanduiding, "nummeraanduidingstatus"),
    },
    TableDef {
        name: "openbareruimte",
        geom: None,
        columns: cols![
            "openbareruimtenaam" => "TEXT",
            "openbareruimtestatus" => "INTEGER",
            "openbareruimtetype" => "INTEGER",
            "gerelateerdewoonplaats" => "TEXT",
            "verkorteopenbareruimtenaam" => "TEXT",
        ],
        indexes: &["identificatie"],
        domains: &[("openbareruimtestatus", "openbareruimtestatus"), ("openbareruimtetype", "openbareruimtetype")],
        actueel: Actueel::Own(Kind::OpenbareRuimte, "openbareruimtestatus"),
    },
    TableDef {
        name: "woonplaats",
        geom: Some(("geovlak", "MULTIPOLYGON")),
        columns: cols!["woonplaatsnaam" => "TEXT", "woonplaatsstatus" => "INTEGER"],
        indexes: &["identificatie"],
        domains: &[("woonplaatsstatus", "woonplaatsstatus")],
        actueel: Actueel::Own(Kind::Woonplaats, "woonplaatsstatus"),
    },
    TableDef {
        name: "ligplaats",
        geom: Some(("geovlak", "POLYGON")),
        columns: cols!["hoofdadres" => "TEXT", "ligplaatsstatus" => "INTEGER"],
        indexes: &["identificatie", "hoofdadres"],
        domains: &[("ligplaatsstatus", "ligplaatsstatus")],
        actueel: Actueel::Own(Kind::Ligplaats, "ligplaatsstatus"),
    },
    TableDef {
        name: "standplaats",
        geom: Some(("geovlak", "POLYGON")),
        columns: cols!["hoofdadres" => "TEXT", "standplaatsstatus" => "INTEGER"],
        indexes: &["identificatie", "hoofdadres"],
        domains: &[("standplaatsstatus", "standplaatsstatus")],
        actueel: Actueel::Own(Kind::Standplaats, "standplaatsstatus"),
    },
    TableDef {
        name: "gemeente_woonplaats",
        geom: None,
        columns: &[
            ("begindatumtijdvakgeldigheid", "DATE"),
            ("einddatumtijdvakgeldigheid", "DATE"),
            ("woonplaatscode", "TEXT"),
            ("gemeentecode", "TEXT"),
            ("status", "INTEGER"),
        ],
        indexes: &["woonplaatscode", "gemeentecode"],
        domains: &[("status", "gemeentewoonplaatsstatus")],
        actueel: Actueel::Own(Kind::GemeenteWoonplaats, "status"),
    },
];

const ADRES_DOMAINS: &[(&str, &str)] = &[
    ("typeadresseerbaarobject", "typeadresseerbaarobject"),
    ("adresseerbaarobjectstatus", "adresseerbaarobjectstatus"),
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
}

/// SQL condition: valid on the peildatum and status is existing or to-be-built.
fn actueel_cond(alias: &str, kind: Kind, status_col: Option<&str>, peil: &str) -> String {
    let col = |c: &str| if alias.is_empty() { format!("\"{c}\"") } else { format!("{alias}.\"{c}\"") };
    let (b, e) = (col("begindatumtijdvakgeldigheid"), col("einddatumtijdvakgeldigheid"));
    let mut s = format!("{b} <= '{peil}' AND ({e} IS NULL OR {e} > '{peil}')");
    if let Some(sc) = status_col {
        let excluded: Vec<String> = kind
            .niet_bestaand_status()
            .iter()
            .map(|v| static_code(kind.known_status(), v).to_string())
            .collect();
        s += &format!(" AND {} NOT IN ({})", col(sc), excluded.join(", "));
    }
    s
}

fn own_cond(kind: Kind, peil: &str) -> String {
    let t = TABLES.iter().find(|t| matches!(t.actueel, Actueel::Own(k, _) if k == kind)).unwrap();
    let Actueel::Own(_, sc) = t.actueel else { unreachable!() };
    actueel_cond("", kind, Some(sc), peil)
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
    domains: Domains,
    tables: HashSet<&'static str>,
    description: String,
}

impl GpkgWriter {
    pub fn create(path: &Path, kinds: &[Kind], extract_date: &str, peil: &str) -> Result<Self> {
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
                CONSTRAINT pk_ttm PRIMARY KEY (table_name, zoom_level));
             CREATE TABLE gpkg_data_columns (
                table_name TEXT NOT NULL, column_name TEXT NOT NULL, name TEXT, title TEXT,
                description TEXT, mime_type TEXT, constraint_name TEXT,
                CONSTRAINT pk_gdc PRIMARY KEY (table_name, column_name),
                CONSTRAINT gdc_tn UNIQUE (table_name, name));
             CREATE TABLE gpkg_data_column_constraints (
                constraint_name TEXT NOT NULL, constraint_type TEXT NOT NULL, value TEXT,
                min NUMERIC, min_is_inclusive BOOLEAN, max NUMERIC, max_is_inclusive BOOLEAN, description TEXT,
                CONSTRAINT gdcc_ntv UNIQUE (constraint_name, constraint_type, value));
             INSERT INTO gpkg_extensions VALUES
                ('gpkg_data_columns', NULL, 'gpkg_schema', 'http://www.geopackage.org/spec/#extension_schema', 'read-write'),
                ('gpkg_data_column_constraints', NULL, 'gpkg_schema', 'http://www.geopackage.org/spec/#extension_schema', 'read-write');",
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
        let description = format!("BAG extract {extract_date}, peildatum {peil}, gemaakt met bagextract2");
        for t in TABLES.iter().filter(|t| tables.contains(t.name)) {
            let mut sql = format!("CREATE TABLE \"{}\" (fid INTEGER PRIMARY KEY NOT NULL", t.name);
            if let Some((g, gt)) = t.geom {
                sql += &format!(", \"{g}\" {gt}");
            }
            for (c, ct) in t.columns {
                sql += &format!(", \"{c}\" {ct}");
            }
            sql += ")";
            conn.execute_batch(&sql)?;
            register_layer(&conn, t.name, t.geom, &description)?;
            register_domains(&conn, t.name, t.domains)?;
        }
        conn.execute_batch("BEGIN")?;
        Ok(GpkgWriter { conn, in_tx: true, domains: Domains::new(), tables, description })
    }

    pub fn write(&mut self, kind: Kind, objs: &[Obj]) -> Result<()> {
        let c = &self.conn;
        let d = &mut self.domains;
        let sd = status_domain(kind);
        match kind {
            Kind::Pand => {
                let mut st = c.prepare_cached(
                    "INSERT INTO pand (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, bouwjaar, pandstatus, geovlak) VALUES (?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.bouwjaar, status, o.geom])?;
                }
            }
            Kind::Verblijfsobject => {
                let mut st = c.prepare_cached(
                    "INSERT INTO verblijfsobject (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, hoofdadres, verblijfsobjectstatus, oppervlakteverblijfsobject, gebruiksdoel, pandidentificatie, geopunt) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
                )?;
                let mut s_doel =
                    c.prepare_cached("INSERT INTO verblijfsobjectgebruiksdoel (verblijfsobjectfid, gebruiksdoel) VALUES (?,?)")?;
                let mut s_pand =
                    c.prepare_cached("INSERT INTO verblijfsobjectpand (verblijfsobjectfid, gerelateerdpand) VALUES (?,?)")?;
                let mut s_neven = nevenadres_stmt(c)?;
                let type_ao = typeao_code("Verblijfsobject");
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    let doel = (!o.gebruiksdoel.is_empty()).then(|| o.gebruiksdoel.join(","));
                    let pand = (!o.panden.is_empty()).then(|| o.panden.join(","));
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.hoofdadres, status, o.oppervlakte, doel, pand, o.geom])?;
                    let fid = c.last_insert_rowid();
                    for g in &o.gebruiksdoel {
                        s_doel.execute(params![fid, d.code("gebruiksdoel", Some(g))])?;
                    }
                    for p in &o.panden {
                        s_pand.execute(params![fid, p])?;
                    }
                    for n in &o.nevenadres {
                        s_neven.execute(params![type_ao, fid, o.identificatie, n])?;
                    }
                }
            }
            Kind::Nummeraanduiding => {
                let mut st = c.prepare_cached(
                    "INSERT INTO nummeraanduiding (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, huisnummer, huisletter, huisnummertoevoeging, postcode, nummeraanduidingstatus, typeadresseerbaarobject, gerelateerdeopenbareruimte, gerelateerdewoonplaats) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    let type_ao = d.code("typeadresseerbaarobject", o.type_ao.as_deref());
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.huisnummer, o.huisletter, o.huisnummertoevoeging, o.postcode, status, type_ao, o.opr_ref, o.wpl_ref])?;
                }
            }
            Kind::OpenbareRuimte => {
                let mut st = c.prepare_cached(
                    "INSERT INTO openbareruimte (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, openbareruimtenaam, openbareruimtestatus, openbareruimtetype, gerelateerdewoonplaats, verkorteopenbareruimtenaam) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    let t = d.code("openbareruimtetype", o.opr_type.as_deref());
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.naam, status, t, o.wpl_ref, o.verkorte_naam])?;
                }
            }
            Kind::Woonplaats => {
                let mut st = c.prepare_cached(
                    "INSERT INTO woonplaats (identificatie, begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, documentnummer, documentdatum, geconstateerd, woonplaatsnaam, woonplaatsstatus, geovlak) VALUES (?,?,?,?,?,?,?,?,?)",
                )?;
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.naam, status, o.geom])?;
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
                let mut s_neven = nevenadres_stmt(c)?;
                let type_ao = typeao_code(label);
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    st.execute(params![o.identificatie, o.begin, o.eind, o.documentnummer, o.documentdatum, o.geconstateerd, o.hoofdadres, status, o.geom])?;
                    let fid = c.last_insert_rowid();
                    for n in &o.nevenadres {
                        s_neven.execute(params![type_ao, fid, o.identificatie, n])?;
                    }
                }
            }
            Kind::GemeenteWoonplaats => {
                let mut st = c.prepare_cached(
                    "INSERT INTO gemeente_woonplaats (begindatumtijdvakgeldigheid, einddatumtijdvakgeldigheid, woonplaatscode, gemeentecode, status) VALUES (?,?,?,?,?)",
                )?;
                for o in objs {
                    let status = d.code(sd, o.status.as_deref());
                    st.execute(params![o.begin, o.eind, o.woonplaatscode, o.gemeentecode, status])?;
                }
            }
        }
        Ok(())
    }

    /// Commit data, build attribute indexes, spatial (R-tree) indexes, extents,
    /// field domains, optionally the `_actueel` views and the `adres` table.
    pub fn finish(mut self, opts: &FinishOptions, log: impl Fn(&str)) -> Result<()> {
        if self.in_tx {
            self.conn.execute_batch("COMMIT")?;
            self.in_tx = false;
        }
        let c = &self.conn;
        {
            let mut st = c.prepare(
                "INSERT INTO gpkg_data_column_constraints (constraint_name, constraint_type, value, description) VALUES (?, 'enum', ?, ?)",
            )?;
            for (name, code, desc) in self.domains.entries() {
                st.execute(params![name, code.to_string(), desc])?;
            }
        }
        let present: Vec<&TableDef> = TABLES.iter().filter(|t| self.tables.contains(t.name)).collect();
        for t in &present {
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
                let cond = match t.actueel {
                    Actueel::Own(kind, sc) => actueel_cond("", kind, Some(sc), peil),
                    Actueel::VboChild => format!(
                        "verblijfsobjectfid IN (SELECT fid FROM verblijfsobject WHERE {})",
                        own_cond(Kind::Verblijfsobject, peil)
                    ),
                    Actueel::Nevenadres => {
                        let parts: Vec<String> = [
                            ("verblijfsobject", Kind::Verblijfsobject, "Verblijfsobject"),
                            ("ligplaats", Kind::Ligplaats, "Ligplaats"),
                            ("standplaats", Kind::Standplaats, "Standplaats"),
                        ]
                        .iter()
                        .filter(|(p, _, _)| self.tables.contains(p))
                        .map(|(p, k, label)| {
                            format!(
                                "(typeadresseerbaarobject = {} AND objectfid IN (SELECT fid FROM \"{p}\" WHERE {}))",
                                typeao_code(label),
                                own_cond(*k, peil)
                            )
                        })
                        .collect();
                        parts.join(" OR ")
                    }
                };
                let v = format!("{}_actueel", t.name);
                c.execute_batch(&format!("CREATE VIEW \"{v}\" AS SELECT * FROM \"{}\" WHERE {cond}", t.name))?;
                register_layer(c, &v, t.geom, &format!("{} actueel en bestaand/te bouwen op {peil}; {}", t.name, self.description))?;
                register_domains(c, &v, t.domains)?;
            }
        }
        if opts.adres {
            let needed = ["verblijfsobject", "nummeraanduiding", "openbareruimte", "woonplaats"];
            if needed.iter().all(|t| self.tables.contains(t)) {
                log("tabel adres");
                build_adres(c, &self.tables, peil, &self.description)?;
                register_domains(c, "adres", ADRES_DOMAINS)?;
                for (i, col) in ["postcode, huisnummer", "nummeraanduiding", "adresseerbaarobject"].iter().enumerate() {
                    log(&format!("index adres({col})"));
                    create_index(c, "adres", i, col)?;
                }
                log("ruimtelijke index adres(geopunt)");
                create_rtree(c, "adres", "geopunt")?;
            } else {
                eprintln!("\ntabel adres overgeslagen: vereist {}", needed.join(", "));
            }
        }
        log("analyze");
        c.execute_batch("ANALYZE")?;
        Ok(())
    }
}

fn register_domains(c: &Connection, table: &str, domains: &[(&str, &str)]) -> Result<()> {
    for (col, dom) in domains {
        c.execute(
            "INSERT INTO gpkg_data_columns (table_name, column_name, constraint_name) VALUES (?, ?, ?)",
            params![table, col, dom],
        )?;
    }
    Ok(())
}

fn create_index(c: &Connection, table: &str, i: usize, col: &str) -> Result<()> {
    let cols = col.split(',').map(|c| format!("\"{}\"", c.trim())).collect::<Vec<_>>().join(",");
    c.execute_batch(&format!("CREATE INDEX \"{table}_idx{i}\" ON \"{table}\" ({cols})"))?;
    Ok(())
}

/// Materialised address table: every actual (hoofd- and neven)adres of an
/// existing / to-be-built verblijfsobject, ligplaats or standplaats, with a point.
fn build_adres(c: &Connection, tables: &HashSet<&'static str>, peil: &str, description: &str) -> Result<()> {
    let mut ao = vec![format!(
        "SELECT {vbo} AS typeao, fid AS objfid, identificatie, hoofdadres, verblijfsobjectstatus AS status, gebruiksdoel, \
         oppervlakteverblijfsobject AS oppervlakte, pandidentificatie, geopunt AS geom FROM verblijfsobject WHERE {cond}",
        vbo = typeao_code("Verblijfsobject"),
        cond = own_cond(Kind::Verblijfsobject, peil)
    )];
    for (t, k, label) in [("ligplaats", Kind::Ligplaats, "Ligplaats"), ("standplaats", Kind::Standplaats, "Standplaats")] {
        if tables.contains(t) {
            let offset = ADRES_STATUS_OFFSET.iter().find(|(kk, _)| *kk == k).unwrap().1;
            ao.push(format!(
                "SELECT {}, fid, identificatie, hoofdadres, {offset} + {t}status, NULL, NULL, NULL, BAG_Centroid(geovlak) FROM {t} WHERE {}",
                typeao_code(label),
                own_cond(k, peil)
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
            adresseerbaarobject TEXT, typeadresseerbaarobject INTEGER, ishoofdadres BOOLEAN,
            openbareruimtenaam TEXT, verkorteopenbareruimtenaam TEXT, huisnummer INTEGER, huisletter TEXT,
            huisnummertoevoeging TEXT, postcode TEXT, woonplaatsnaam TEXT, woonplaatscode TEXT, gemeentecode TEXT,
            adresseerbaarobjectstatus INTEGER, gebruiksdoel TEXT, oppervlakte INTEGER, pandidentificatie TEXT);
         CREATE TEMP TABLE ao AS {ao};
         CREATE INDEX temp.ao_idx ON ao (typeao, objfid);
         BEGIN;
         INSERT INTO adres (geopunt, nummeraanduiding, adresseerbaarobject, typeadresseerbaarobject, ishoofdadres,
            openbareruimtenaam, verkorteopenbareruimtenaam, huisnummer, huisletter, huisnummertoevoeging, postcode,
            woonplaatsnaam, woonplaatscode, gemeentecode, adresseerbaarobjectstatus, gebruiksdoel, oppervlakte, pandidentificatie)
         SELECT ao.geom, n.identificatie, ao.identificatie, ao.typeao, a.hoofd,
            o.openbareruimtenaam, o.verkorteopenbareruimtenaam, n.huisnummer, n.huisletter, n.huisnummertoevoeging, n.postcode,
            w.woonplaatsnaam, {wpl_ref}, {gwr_col}, ao.status, ao.gebruiksdoel, ao.oppervlakte, ao.pandidentificatie
         FROM (SELECT rowid AS aorow, hoofdadres AS num, 1 AS hoofd FROM ao
               UNION ALL
               SELECT ao.rowid, ne.nevenadres, 0 FROM adresseerbaarobjectnevenadres ne
               JOIN ao ON ao.typeao = ne.typeadresseerbaarobject AND ao.objfid = ne.objectfid) a
         JOIN ao ON ao.rowid = a.aorow
         JOIN nummeraanduiding n ON n.identificatie = a.num AND {num_cond}
         LEFT JOIN openbareruimte o ON o.identificatie = n.gerelateerdeopenbareruimte AND {opr_cond}
         LEFT JOIN woonplaats w ON w.identificatie = {wpl_ref} AND {wpl_cond}
         {gwr_join};
         COMMIT;
         DROP TABLE temp.ao;",
        ao = ao.join(" UNION ALL "),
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

fn nevenadres_stmt(c: &Connection) -> rusqlite::Result<rusqlite::CachedStatement<'_>> {
    c.prepare_cached(
        "INSERT INTO adresseerbaarobjectnevenadres (typeadresseerbaarobject, objectfid, identificatie, nevenadres) VALUES (?,?,?,?)",
    )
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
