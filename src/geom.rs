//! Geometry helpers: GML posList parsing and GeoPackage geometry blob encoding.

pub const SRS_RD: i32 = 28992;

pub type Ring = Vec<[f64; 2]>;
/// First ring is the exterior, the rest are interiors.
pub type Polygon = Vec<Ring>;

#[derive(Default, Clone, Copy)]
pub struct Envelope {
    pub minx: f64,
    pub maxx: f64,
    pub miny: f64,
    pub maxy: f64,
}

impl Envelope {
    fn empty() -> Self {
        Envelope {
            minx: f64::INFINITY,
            maxx: f64::NEG_INFINITY,
            miny: f64::INFINITY,
            maxy: f64::NEG_INFINITY,
        }
    }
    fn add(&mut self, p: &[f64; 2]) {
        self.minx = self.minx.min(p[0]);
        self.maxx = self.maxx.max(p[0]);
        self.miny = self.miny.min(p[1]);
        self.maxy = self.maxy.max(p[1]);
    }
}

/// Parse a GML posList / pos into 2D coordinates (extra dimensions are dropped).
pub fn parse_pos_list(text: &str, dim: usize) -> Result<Ring, String> {
    let dim = dim.max(2);
    let mut ring = Vec::with_capacity(text.len() / (dim * 10) + 1);
    let mut it = text.split_ascii_whitespace();
    loop {
        let Some(xs) = it.next() else { break };
        let ys = it.next().ok_or_else(|| format!("odd coordinate count in '{text}'"))?;
        let x: f64 = xs.parse().map_err(|_| format!("bad coordinate '{xs}'"))?;
        let y: f64 = ys.parse().map_err(|_| format!("bad coordinate '{ys}'"))?;
        for _ in 2..dim {
            it.next();
        }
        ring.push([x, y]);
    }
    Ok(ring)
}

// --- GeoPackage binary header + WKB (little endian) ---------------------------

const WKB_POINT: u32 = 1;
const WKB_POLYGON: u32 = 3;
const WKB_MULTIPOLYGON: u32 = 6;

/// GeoPackage binary header: magic, version, flags (little endian, envelope type), srs id, envelope.
fn header(buf: &mut Vec<u8>, env: Option<&Envelope>) {
    buf.extend_from_slice(b"GP");
    buf.push(0); // version
    // flags: bit0 = little endian, bits 1-3 = envelope type (0 = none, 1 = xy)
    buf.push(if env.is_some() { 0b0000_0011 } else { 0b0000_0001 });
    buf.extend_from_slice(&SRS_RD.to_le_bytes());
    if let Some(e) = env {
        for v in [e.minx, e.maxx, e.miny, e.maxy] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
}

fn polygons_envelope(polys: &[Polygon]) -> Envelope {
    let mut env = Envelope::empty();
    for poly in polys {
        if let Some(ext) = poly.first() {
            for p in ext {
                env.add(p);
            }
        }
    }
    env
}

fn wkb_polygon_body(buf: &mut Vec<u8>, poly: &Polygon) {
    buf.extend_from_slice(&(poly.len() as u32).to_le_bytes());
    for ring in poly {
        buf.extend_from_slice(&(ring.len() as u32).to_le_bytes());
        for p in ring {
            buf.extend_from_slice(&p[0].to_le_bytes());
            buf.extend_from_slice(&p[1].to_le_bytes());
        }
    }
}

fn polygon_size(poly: &Polygon) -> usize {
    4 + poly.iter().map(|r| 4 + r.len() * 16).sum::<usize>()
}

pub fn gpkg_point(x: f64, y: f64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + 21);
    header(&mut buf, None);
    buf.push(1);
    buf.extend_from_slice(&WKB_POINT.to_le_bytes());
    buf.extend_from_slice(&x.to_le_bytes());
    buf.extend_from_slice(&y.to_le_bytes());
    buf
}

/// Polygons get an xy envelope in the header (points do not need one, as GDAL does).
pub fn gpkg_polygon(poly: &Polygon) -> Vec<u8> {
    let env = polygons_envelope(std::slice::from_ref(poly));
    let mut buf = Vec::with_capacity(8 + 32 + 5 + polygon_size(poly));
    header(&mut buf, Some(&env));
    buf.push(1);
    buf.extend_from_slice(&WKB_POLYGON.to_le_bytes());
    wkb_polygon_body(&mut buf, poly);
    buf
}

pub fn gpkg_multipolygon(polys: &[Polygon]) -> Vec<u8> {
    let env = polygons_envelope(polys);
    let size: usize = polys.iter().map(|p| 5 + polygon_size(p)).sum();
    let mut buf = Vec::with_capacity(8 + 32 + 9 + size);
    header(&mut buf, Some(&env));
    buf.push(1);
    buf.extend_from_slice(&WKB_MULTIPOLYGON.to_le_bytes());
    buf.extend_from_slice(&(polys.len() as u32).to_le_bytes());
    for poly in polys {
        buf.push(1);
        buf.extend_from_slice(&WKB_POLYGON.to_le_bytes());
        wkb_polygon_body(&mut buf, poly);
    }
    buf
}

/// Area weighted centroid of a polygon (holes subtracted). Falls back to the
/// vertex average for degenerate polygons.
pub fn polygon_centroid(poly: &Polygon) -> Option<[f64; 2]> {
    let ext = poly.first()?;
    if ext.is_empty() {
        return None;
    }
    // translate to first vertex for numeric stability with RD coordinates
    let [ox, oy] = ext[0];
    let mut a_tot = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for (i, ring) in poly.iter().enumerate() {
        let (mut a, mut x, mut y) = (0.0, 0.0, 0.0);
        for w in ring.windows(2) {
            let (x0, y0) = (w[0][0] - ox, w[0][1] - oy);
            let (x1, y1) = (w[1][0] - ox, w[1][1] - oy);
            let c = x0 * y1 - x1 * y0;
            a += c;
            x += (x0 + x1) * c;
            y += (y0 + y1) * c;
        }
        // exterior counts positive, interiors negative, regardless of orientation
        let sign = if (i == 0) == (a >= 0.0) { 1.0 } else { -1.0 };
        a_tot += sign * a;
        cx += sign * x;
        cy += sign * y;
    }
    if a_tot.abs() < 1e-12 {
        let n = ext.len() as f64;
        let sx: f64 = ext.iter().map(|p| p[0]).sum();
        let sy: f64 = ext.iter().map(|p| p[1]).sum();
        return Some([sx / n, sy / n]);
    }
    Some([ox + cx / (3.0 * a_tot), oy + cy / (3.0 * a_tot)])
}

// --- reading GeoPackage blobs back (for the SQL functions used by the R-tree) ---

pub struct BlobInfo {
    pub empty: bool,
    pub env: Option<Envelope>,
}

pub fn blob_info(blob: &[u8]) -> Option<BlobInfo> {
    if blob.len() < 8 || &blob[0..2] != b"GP" {
        return None;
    }
    let flags = blob[3];
    let le = flags & 1 == 1;
    let empty = flags & 0b1_0000 != 0;
    let env_type = (flags >> 1) & 0b111;
    let env_len = match env_type {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        _ => return None,
    };
    let rd = |b: &[u8]| -> f64 {
        let a: [u8; 8] = b.try_into().unwrap();
        if le { f64::from_le_bytes(a) } else { f64::from_be_bytes(a) }
    };
    if env_type != 0 {
        if blob.len() < 8 + env_len {
            return None;
        }
        let e = &blob[8..];
        return Some(BlobInfo {
            empty,
            env: Some(Envelope { minx: rd(&e[0..8]), maxx: rd(&e[8..16]), miny: rd(&e[16..24]), maxy: rd(&e[24..32]) }),
        });
    }
    // no envelope in the header: compute it from the WKB
    let mut r = WkbReader { b: &blob[8..], le: true };
    let mut env = Envelope::empty();
    wkb_envelope(&mut r, &mut env)?;
    if env.minx > env.maxx || env.minx.is_nan() {
        return Some(BlobInfo { empty: true, env: None });
    }
    Some(BlobInfo { empty, env: Some(env) })
}

fn wkb_envelope(r: &mut WkbReader, env: &mut Envelope) -> Option<()> {
    r.le = r.u8()? == 1;
    let t = r.u32()? % 1000;
    let mut points = |r: &mut WkbReader, n: usize| -> Option<()> {
        for _ in 0..n {
            env.add(&[r.f64()?, r.f64()?]);
        }
        Some(())
    };
    match t {
        1 => points(r, 1),
        2 => {
            let n = r.u32()? as usize;
            points(r, n)
        }
        3 => {
            for _ in 0..r.u32()? {
                let n = r.u32()? as usize;
                points(r, n)?;
            }
            Some(())
        }
        4..=7 => {
            for _ in 0..r.u32()? {
                wkb_envelope(r, env)?;
            }
            Some(())
        }
        _ => None,
    }
}

/// Representative point of a GeoPackage geometry blob as a GeoPackage point blob:
/// points are returned as-is, (multi)polygons give the centroid of their first polygon.
pub fn blob_centroid(blob: &[u8]) -> Option<Vec<u8>> {
    if blob.len() < 8 || &blob[0..2] != b"GP" {
        return None;
    }
    let env_len = match (blob[3] >> 1) & 0b111 {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        _ => return None,
    };
    let mut r = WkbReader { b: blob.get(8 + env_len..)?, le: true };
    r.le = r.u8()? == 1;
    let t = r.u32()? % 1000;
    match t {
        WKB_POINT => {
            let (x, y) = (r.f64()?, r.f64()?);
            Some(gpkg_point(x, y))
        }
        WKB_POLYGON | WKB_MULTIPOLYGON => {
            if t == WKB_MULTIPOLYGON {
                if r.u32()? == 0 {
                    return None;
                }
                r.le = r.u8()? == 1;
                r.u32()?;
            }
            let nrings = r.u32()? as usize;
            let mut poly = Vec::with_capacity(nrings);
            for _ in 0..nrings {
                let n = r.u32()? as usize;
                let mut ring = Vec::with_capacity(n);
                for _ in 0..n {
                    ring.push([r.f64()?, r.f64()?]);
                }
                poly.push(ring);
            }
            polygon_centroid(&poly).map(|[x, y]| gpkg_point(x, y))
        }
        _ => None,
    }
}

struct WkbReader<'a> {
    b: &'a [u8],
    le: bool,
}

impl WkbReader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (h, t) = self.b.split_at_checked(N)?;
        self.b = t;
        h.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|a| a[0])
    }
    fn u32(&mut self) -> Option<u32> {
        let a = self.take::<4>()?;
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }
    fn f64(&mut self) -> Option<f64> {
        let a = self.take::<8>()?;
        Some(if self.le { f64::from_le_bytes(a) } else { f64::from_be_bytes(a) })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn centroid_from_blob() {
        let sq = vec![vec![[0.0, 0.0], [4.0, 0.0], [4.0, 2.0], [0.0, 2.0], [0.0, 0.0]]];
        let expect = gpkg_point(2.0, 1.0);
        assert_eq!(blob_centroid(&gpkg_polygon(&sq)).unwrap(), expect);
        assert_eq!(blob_centroid(&gpkg_multipolygon(&[sq])).unwrap(), expect);
        assert_eq!(blob_centroid(&expect).unwrap(), expect);
    }

    use super::*;

    #[test]
    fn poslist_3d() {
        let r = parse_pos_list("1 2 0.0 3 4 0.0", 3).unwrap();
        assert_eq!(r, vec![[1.0, 2.0], [3.0, 4.0]]);
    }

    #[test]
    fn centroid_square_with_hole() {
        let ext = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]];
        let c = polygon_centroid(&vec![ext.clone()]).unwrap();
        assert!((c[0] - 5.0).abs() < 1e-9 && (c[1] - 5.0).abs() < 1e-9);
        let hole = vec![[0.0, 0.0], [5.0, 0.0], [5.0, 10.0], [0.0, 10.0], [0.0, 0.0]];
        let c = polygon_centroid(&vec![ext, hole]).unwrap();
        assert!((c[0] - 7.5).abs() < 1e-9, "{c:?}");
    }

    #[test]
    fn blob_roundtrip() {
        let poly = vec![vec![[1.0, 2.0], [3.0, 2.0], [3.0, 5.0], [1.0, 2.0]]];
        let e = blob_info(&gpkg_polygon(&poly)).unwrap().env.unwrap();
        assert_eq!((e.minx, e.maxx, e.miny, e.maxy), (1.0, 3.0, 2.0, 5.0));
        let e = blob_info(&gpkg_point(7.0, 8.0)).unwrap().env.unwrap();
        assert_eq!((e.minx, e.maxy), (7.0, 8.0));
    }
}
