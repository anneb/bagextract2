//! Streaming parser for the BAG 2.0 extract XML files (one "deelbestand" at a time).

use anyhow::{Context, Result, bail};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use crate::geom::{self, Polygon};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Pand,
    Verblijfsobject,
    Nummeraanduiding,
    OpenbareRuimte,
    Woonplaats,
    Ligplaats,
    Standplaats,
    GemeenteWoonplaats,
}

impl Kind {
    pub const ALL: [Kind; 8] = [
        Kind::Pand,
        Kind::Verblijfsobject,
        Kind::Nummeraanduiding,
        Kind::OpenbareRuimte,
        Kind::Woonplaats,
        Kind::Ligplaats,
        Kind::Standplaats,
        Kind::GemeenteWoonplaats,
    ];

    /// Code used in the Kadaster file names (9999PND08112026.zip etc.)
    pub fn code(self) -> &'static str {
        match self {
            Kind::Pand => "PND",
            Kind::Verblijfsobject => "VBO",
            Kind::Nummeraanduiding => "NUM",
            Kind::OpenbareRuimte => "OPR",
            Kind::Woonplaats => "WPL",
            Kind::Ligplaats => "LIG",
            Kind::Standplaats => "STA",
            Kind::GemeenteWoonplaats => "GWR",
        }
    }

    pub fn from_code(code: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.code().eq_ignore_ascii_case(code))
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Pand => "pand",
            Kind::Verblijfsobject => "verblijfsobject",
            Kind::Nummeraanduiding => "nummeraanduiding",
            Kind::OpenbareRuimte => "openbareruimte",
            Kind::Woonplaats => "woonplaats",
            Kind::Ligplaats => "ligplaats",
            Kind::Standplaats => "standplaats",
            Kind::GemeenteWoonplaats => "gemeente_woonplaats",
        }
    }

    /// Recognise a Kadaster zip file name; returns kind and extract date (YYYY-MM-DD).
    pub fn from_filename(name: &str) -> Option<(Kind, String)> {
        let stem = name.strip_suffix(".zip").or_else(|| name.strip_suffix(".ZIP"))?;
        let (kind, date) = if let Some(d) = stem.strip_prefix("GEM-WPL-RELATIE-") {
            (Kind::GemeenteWoonplaats, d)
        } else {
            // 4 digit prefix + 3 letter code + DDMMYYYY
            if stem.len() != 15 || !stem.is_char_boundary(4) || !stem.is_char_boundary(7) {
                return None;
            }
            if !stem[..4].bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let kind = Kind::from_code(&stem[4..7]).filter(|k| *k != Kind::GemeenteWoonplaats)?;
            (kind, &stem[7..])
        };
        if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((kind, format!("{}-{}-{}", &date[4..8], &date[2..4], &date[0..2])))
    }

    /// Status values that are known (from the original converter / BAG catalogus).
    pub fn known_status(self) -> &'static [&'static str] {
        match self {
            Kind::Pand => &[
                "Bouwvergunning verleend",
                "Niet gerealiseerd pand",
                "Bouw gestart",
                "Pand in gebruik (niet ingemeten)",
                "Pand in gebruik",
                "Sloopvergunning verleend",
                "Pand gesloopt",
                "Pand buiten gebruik",
                "Verbouwing pand",
                "Pand ten onrechte opgevoerd",
            ],
            Kind::Verblijfsobject => &[
                "Verblijfsobject gevormd",
                "Niet gerealiseerd verblijfsobject",
                "Verblijfsobject in gebruik (niet ingemeten)",
                "Verbouwing verblijfsobject",
                "Verblijfsobject in gebruik",
                "Verblijfsobject ingetrokken",
                "Verblijfsobject buiten gebruik",
                "Verblijfsobject ten onrechte opgevoerd",
            ],
            Kind::Nummeraanduiding | Kind::OpenbareRuimte => &["Naamgeving uitgegeven", "Naamgeving ingetrokken"],
            Kind::Woonplaats => &["Woonplaats aangewezen", "Woonplaats ingetrokken"],
            Kind::Ligplaats | Kind::Standplaats => &["Plaats aangewezen", "Plaats ingetrokken"],
            Kind::GemeenteWoonplaats => &["voorlopig", "definitief"],
        }
    }

    /// Status values for objects that do not exist and will not be built
    /// (anymore). Objects that exist or are still to be built (e.g. 'Bouwvergunning
    /// verleend', 'Verblijfsobject gevormd') are kept.
    pub fn niet_bestaand_status(self) -> &'static [&'static str] {
        match self {
            Kind::Pand => &["Niet gerealiseerd pand", "Pand gesloopt", "Pand ten onrechte opgevoerd"],
            Kind::Verblijfsobject => &[
                "Niet gerealiseerd verblijfsobject",
                "Verblijfsobject ingetrokken",
                "Verblijfsobject ten onrechte opgevoerd",
            ],
            Kind::Nummeraanduiding | Kind::OpenbareRuimte => &["Naamgeving ingetrokken"],
            Kind::Woonplaats => &["Woonplaats ingetrokken"],
            Kind::Ligplaats | Kind::Standplaats => &["Plaats ingetrokken"],
            Kind::GemeenteWoonplaats => &["voorlopig"],
        }
    }
}

#[derive(Clone)]
pub struct Filter {
    /// YYYY-MM-DD
    pub peildatum: String,
    /// only keep the voorkomen that is valid on the peildatum
    pub only_current: bool,
    /// drop objects with a status like 'gesloopt', 'ingetrokken', ...
    pub only_existing: bool,
}

impl Filter {
    fn keep(&self, kind: Kind, obj: &Obj) -> bool {
        if self.only_current {
            let peil = self.peildatum.as_str();
            match obj.begin.as_deref() {
                Some(b) if date_part(b) <= peil => {}
                _ => return false,
            }
            if let Some(e) = obj.eind.as_deref()
                && date_part(e) <= peil
            {
                return false;
            }
        }
        if self.only_existing
            && let Some(s) = obj.status.as_deref()
            && kind.niet_bestaand_status().contains(&s)
        {
            return false;
        }
        true
    }
}

fn date_part(s: &str) -> &str {
    if s.len() > 10 && s.is_char_boundary(10) { &s[..10] } else { s }
}

/// One BAG object (one "voorkomen"). Fields not relevant to the kind stay empty.
#[derive(Default, Debug)]
pub struct Obj {
    pub identificatie: Option<String>,
    pub begin: Option<String>,
    pub eind: Option<String>,
    pub status: Option<String>,
    pub documentdatum: Option<String>,
    pub documentnummer: Option<String>,
    pub geconstateerd: Option<bool>,
    pub bouwjaar: Option<i64>,
    pub oppervlakte: Option<i64>,
    pub huisnummer: Option<i64>,
    pub huisletter: Option<String>,
    pub huisnummertoevoeging: Option<String>,
    pub postcode: Option<String>,
    pub type_ao: Option<String>,
    pub naam: Option<String>,
    pub opr_type: Option<String>,
    pub verkorte_naam: Option<String>,
    pub hoofdadres: Option<String>,
    pub nevenadres: Vec<String>,
    pub gebruiksdoel: Vec<String>,
    pub panden: Vec<String>,
    pub opr_ref: Option<String>,
    pub wpl_ref: Option<String>,
    pub woonplaatscode: Option<String>,
    pub gemeentecode: Option<String>,
    /// GeoPackage geometry blob
    pub geom: Option<Vec<u8>>,
}

pub struct ParseResult {
    pub objs: Vec<Obj>,
    /// number of objects in the file before filtering
    pub total: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tag {
    BagObject,
    GemeenteWoonplaatsRelatie,
    Identificatie,
    BeginGeldigheid,
    EindGeldigheid,
    Status,
    Documentdatum,
    Documentnummer,
    Geconstateerd,
    OorspronkelijkBouwjaar,
    Oppervlakte,
    Huisnummer,
    Huisletter,
    Huisnummertoevoeging,
    Postcode,
    TypeAdresseerbaarObject,
    Naam,
    Type,
    VerkorteNaam,
    VerkorteNaamOpenbareRuimte,
    Gebruiksdoel,
    NummeraanduidingRef,
    PandRef,
    OpenbareRuimteRef,
    WoonplaatsRef,
    HeeftAlsHoofdadres,
    HeeftAlsNevenadres,
    GerelateerdeWoonplaats,
    GerelateerdeGemeente,
    Polygon,
    Point,
    MultiSurface,
    PosList,
    Pos,
    Other,
}

fn tag_of(local: &str) -> Tag {
    match local {
       "bagObject" => Tag::BagObject,
       "GemeenteWoonplaatsRelatie" => Tag::GemeenteWoonplaatsRelatie,
       "identificatie" => Tag::Identificatie,
       "beginGeldigheid" |"begindatumTijdvakGeldigheid" => Tag::BeginGeldigheid,
       "eindGeldigheid" |"einddatumTijdvakGeldigheid" => Tag::EindGeldigheid,
       "status" => Tag::Status,
       "documentdatum" => Tag::Documentdatum,
       "documentnummer" => Tag::Documentnummer,
       "geconstateerd" => Tag::Geconstateerd,
       "oorspronkelijkBouwjaar" => Tag::OorspronkelijkBouwjaar,
       "oppervlakte" => Tag::Oppervlakte,
       "huisnummer" => Tag::Huisnummer,
       "huisletter" => Tag::Huisletter,
       "huisnummertoevoeging" => Tag::Huisnummertoevoeging,
       "postcode" => Tag::Postcode,
       "typeAdresseerbaarObject" => Tag::TypeAdresseerbaarObject,
       "naam" => Tag::Naam,
       "type" => Tag::Type,
       "verkorteNaam" => Tag::VerkorteNaam,
       "VerkorteNaamOpenbareRuimte" => Tag::VerkorteNaamOpenbareRuimte,
       "gebruiksdoel" => Tag::Gebruiksdoel,
       "NummeraanduidingRef" => Tag::NummeraanduidingRef,
       "PandRef" => Tag::PandRef,
       "OpenbareRuimteRef" => Tag::OpenbareRuimteRef,
       "WoonplaatsRef" => Tag::WoonplaatsRef,
       "heeftAlsHoofdadres" => Tag::HeeftAlsHoofdadres,
       "heeftAlsNevenadres" => Tag::HeeftAlsNevenadres,
       "gerelateerdeWoonplaats" => Tag::GerelateerdeWoonplaats,
       "gerelateerdeGemeente" => Tag::GerelateerdeGemeente,
       "Polygon" => Tag::Polygon,
       "Point" => Tag::Point,
       "MultiSurface" => Tag::MultiSurface,
       "posList" => Tag::PosList,
       "pos" => Tag::Pos,
        _ => Tag::Other,
    }
}

fn srs_dimension(e: &BytesStart) -> Option<usize> {
    e.try_get_attribute("srsDimension").ok().flatten().and_then(|a| a.value.trim().parse().ok())
}

/// Geometry state while inside one record.
#[derive(Default)]
struct GeomState {
    dim: usize,
    multi_dim: Option<usize>,
    cur_poly: Option<Polygon>,
    polys: Vec<Polygon>,
    point: Option<[f64; 2]>,
}

pub fn parse(kind: Kind, xml: &[u8], filter: &Filter) -> Result<ParseResult> {
    let text = std::str::from_utf8(xml).context("XML is not valid UTF-8")?;
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_end_names = false;

    let mut stack: Vec<Tag> = Vec::with_capacity(32);
    let mut buf = String::with_capacity(4096);
    // record: object being built + index of its element in `stack`
    let mut rec: Option<(Obj, usize)> = None;
    let mut gs = GeomState::default();
    let mut objs = Vec::new();
    let mut total = 0usize;

    loop {
        let ev = reader
            .read_event()
            .with_context(|| format!("XML error at byte {}", reader.buffer_position()))?;
        match ev {
            Event::Start(e) => {
                let tag = tag_of(e.local_name().as_ref());
                let parent = stack.last().copied();
                stack.push(tag);
                buf.clear();
                if rec.is_none() {
                    if parent == Some(Tag::BagObject) || tag == Tag::GemeenteWoonplaatsRelatie {
                        rec = Some((Obj::default(), stack.len() - 1));
                        gs = GeomState { dim: 2, ..Default::default() };
                    }
                    continue;
                }
                match tag {
                    Tag::MultiSurface => gs.multi_dim = srs_dimension(&e),
                    Tag::Polygon => {
                        gs.dim = srs_dimension(&e).or(gs.multi_dim).unwrap_or(2);
                        gs.cur_poly = Some(Vec::with_capacity(1));
                    }
                    Tag::Point => gs.dim = srs_dimension(&e).unwrap_or(2),
                    Tag::PosList | Tag::Pos => {
                        if let Some(d) = srs_dimension(&e) {
                            gs.dim = d;
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(t) => {
                if rec.is_some() {
                    buf.push_str(&t);
                }
            }
            Event::CData(t) => {
                if rec.is_some() {
                    buf.push_str(&t);
                }
            }
            Event::GeneralRef(r) => {
                if rec.is_some() {
                    if let Some(c) = r.resolve_char_ref()? {
                        buf.push(c);
                    } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(&r) {
                        buf.push_str(s);
                    } else {
                        bail!("unknown entity &{};", &*r);
                    }
                }
            }
            Event::End(_) => {
                let Some(tag) = stack.pop() else { bail!("unbalanced XML") };
                let Some(rec_idx) = rec.as_ref().map(|r| r.1) else { continue };
                let depth = stack.len();
                if depth == rec_idx {
                    // end of record
                    let (mut obj, _) = rec.take().unwrap();
                    total += 1;
                    if filter.keep(kind, &obj) {
                        obj.geom = build_geometry(kind, &mut gs);
                        objs.push(obj);
                    }
                    continue;
                }
                let parent = stack.last().copied().unwrap_or(Tag::Other);
                let obj = &mut rec.as_mut().unwrap().0;
                let direct = depth == rec_idx + 1;
                let val = buf.trim();
                match tag {
                    Tag::Identificatie => match parent {
                        Tag::GerelateerdeWoonplaats => obj.woonplaatscode = Some(val.to_owned()),
                        Tag::GerelateerdeGemeente => obj.gemeentecode = Some(val.to_owned()),
                        _ if direct => obj.identificatie = Some(val.to_owned()),
                        _ => {}
                    },
                    Tag::BeginGeldigheid => obj.begin = Some(val.to_owned()),
                    Tag::EindGeldigheid => obj.eind = Some(val.to_owned()),
                    Tag::Status if direct => obj.status = Some(val.to_owned()),
                    Tag::Documentdatum if direct => obj.documentdatum = Some(val.to_owned()),
                    Tag::Documentnummer if direct => obj.documentnummer = Some(val.to_owned()),
                    Tag::Geconstateerd if direct => obj.geconstateerd = Some(val == "J"),
                    Tag::OorspronkelijkBouwjaar => obj.bouwjaar = val.parse().ok(),
                    Tag::Oppervlakte if direct => obj.oppervlakte = val.parse().ok(),
                    Tag::Huisnummer => obj.huisnummer = val.parse().ok(),
                    Tag::Huisletter => obj.huisletter = Some(val.to_owned()),
                    Tag::Huisnummertoevoeging => obj.huisnummertoevoeging = Some(val.to_owned()),
                    Tag::Postcode => obj.postcode = Some(val.to_owned()),
                    Tag::TypeAdresseerbaarObject => obj.type_ao = Some(val.to_owned()),
                    Tag::Naam if direct => obj.naam = Some(val.to_owned()),
                    Tag::Type if direct => obj.opr_type = Some(val.to_owned()),
                    Tag::VerkorteNaam if parent == Tag::VerkorteNaamOpenbareRuimte => {
                        obj.verkorte_naam = Some(val.to_owned())
                    }
                    Tag::Gebruiksdoel => obj.gebruiksdoel.push(val.to_owned()),
                    Tag::NummeraanduidingRef => match parent {
                        Tag::HeeftAlsHoofdadres => obj.hoofdadres = Some(val.to_owned()),
                        Tag::HeeftAlsNevenadres => obj.nevenadres.push(val.to_owned()),
                        _ => {}
                    },
                    Tag::PandRef => obj.panden.push(val.to_owned()),
                    Tag::OpenbareRuimteRef => obj.opr_ref = Some(val.to_owned()),
                    Tag::WoonplaatsRef => obj.wpl_ref = Some(val.to_owned()),
                    Tag::PosList => {
                        let ring = geom::parse_pos_list(val, gs.dim).map_err(anyhow::Error::msg)?;
                        if let Some(p) = gs.cur_poly.as_mut() {
                            p.push(ring);
                        }
                    }
                    Tag::Pos if parent == Tag::Point => {
                        let r = geom::parse_pos_list(val, gs.dim).map_err(anyhow::Error::msg)?;
                        gs.point = r.first().copied();
                    }
                    Tag::Polygon => {
                        if let Some(p) = gs.cur_poly.take()
                            && !p.is_empty()
                        {
                            gs.polys.push(p);
                        }
                    }
                    _ => {}
                }
                buf.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(ParseResult { objs, total })
}

fn build_geometry(kind: Kind, gs: &mut GeomState) -> Option<Vec<u8>> {
    match kind {
        Kind::Pand | Kind::Ligplaats | Kind::Standplaats => gs.polys.first().map(geom::gpkg_polygon),
        Kind::Woonplaats => (!gs.polys.is_empty()).then(|| geom::gpkg_multipolygon(&gs.polys)),
        Kind::Verblijfsobject => gs
            .point
            .or_else(|| gs.polys.first().and_then(geom::polygon_centroid))
            .map(|[x, y]| geom::gpkg_point(x, y)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Filter {
        Filter { peildatum: "2026-11-25".into(), only_current: false, only_existing: false }
    }

    #[test]
    fn filename() {
        assert_eq!(Kind::from_filename("9999PND08112026.zip"), Some((Kind::Pand, "2026-11-08".into())));
        assert_eq!(
            Kind::from_filename("GEM-WPL-RELATIE-08112026.zip"),
            Some((Kind::GemeenteWoonplaats, "2026-11-08".into()))
        );
        assert_eq!(Kind::from_filename("9999InOnderzoek08112026.zip"), None);
    }

    #[test]
    fn vbo() {
        let xml = r#"<x xmlns:O="o" xmlns:H="h" xmlns:R="r" xmlns:gml="g"><sl:stand><b:bagObject><O:Verblijfsobject>
<O:heeftAlsHoofdadres><R:NummeraanduidingRef domein="x">0001</R:NummeraanduidingRef></O:heeftAlsHoofdadres>
<O:heeftAlsNevenadres><R:NummeraanduidingRef>0002</R:NummeraanduidingRef><R:NummeraanduidingRef>0003</R:NummeraanduidingRef></O:heeftAlsNevenadres>
<O:voorkomen><H:Voorkomen><H:beginGeldigheid>2018-03-26</H:beginGeldigheid><H:eindGeldigheid>2018-04-04</H:eindGeldigheid></H:Voorkomen></O:voorkomen>
<O:identificatie domein="NL.IMBAG.Verblijfsobject">0000010000057469</O:identificatie>
<O:geometrie><O:punt><gml:Point srsDimension="3"><gml:pos>188391.884 334586.439 0.0</gml:pos></gml:Point></O:punt></O:geometrie>
<O:gebruiksdoel>woonfunctie</O:gebruiksdoel><O:gebruiksdoel>winkelfunctie</O:gebruiksdoel>
<O:oppervlakte>72</O:oppervlakte><O:status>Verblijfsobject in gebruik</O:status><O:geconstateerd>N</O:geconstateerd>
<O:documentnummer>A &amp; B</O:documentnummer>
<O:maaktDeelUitVan><R:PandRef>1883100000010452</R:PandRef></O:maaktDeelUitVan>
</O:Verblijfsobject></b:bagObject></sl:stand></x>"#;
        let r = parse(Kind::Verblijfsobject, xml.as_bytes(), &all()).unwrap();
        assert_eq!(r.total, 1);
        let o = &r.objs[0];
        assert_eq!(o.identificatie.as_deref(), Some("0000010000057469"));
        assert_eq!(o.hoofdadres.as_deref(), Some("0001"));
        assert_eq!(o.nevenadres, vec!["0002", "0003"]);
        assert_eq!(o.gebruiksdoel, vec!["woonfunctie", "winkelfunctie"]);
        assert_eq!(o.panden, vec!["1883100000010452"]);
        assert_eq!(o.oppervlakte, Some(72));
        assert_eq!(o.eind.as_deref(), Some("2018-04-04"));
        assert_eq!(o.documentnummer.as_deref(), Some("A & B"));
        assert!(o.geom.is_some());

        let cur = Filter { only_current: true, ..all() };
        assert_eq!(parse(Kind::Verblijfsobject, xml.as_bytes(), &cur).unwrap().objs.len(), 0);
    }

    #[test]
    fn woonplaats_multi() {
        let xml = r#"<x><b:bagObject><O:Woonplaats><O:identificatie>1000</O:identificatie><O:naam>Hoogerheide</O:naam>
<O:geometrie><O:multivlak><gml:MultiSurface srsDimension="2">
<gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>0 0 1 0 1 1 0 0</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
<gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>5 5 6 5 6 6 5 5</gml:posList></gml:LinearRing></gml:exterior>
<gml:interior><gml:LinearRing><gml:posList>5.1 5.1 5.2 5.1 5.2 5.2 5.1 5.1</gml:posList></gml:LinearRing></gml:interior></gml:Polygon></gml:surfaceMember>
</gml:MultiSurface></O:multivlak></O:geometrie><O:status>Woonplaats aangewezen</O:status></O:Woonplaats></b:bagObject></x>"#;
        let r = parse(Kind::Woonplaats, xml.as_bytes(), &all()).unwrap();
        let g = r.objs[0].geom.as_ref().unwrap();
        // header 8 + envelope 32, then wkb: byteorder + type(6) + npolys(2)
        assert_eq!(u32::from_le_bytes(g[41..45].try_into().unwrap()), 6);
        assert_eq!(u32::from_le_bytes(g[45..49].try_into().unwrap()), 2);
        assert_eq!(r.objs[0].naam.as_deref(), Some("Hoogerheide"));
    }
}
