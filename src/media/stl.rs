//! STL, binary and ASCII: a triangle soup with a stored normal per facet and nothing else.

use super::math3d::Vec3;

/// Binary STL: an 80-byte header, a `u32` count, then 50 bytes a facet.
const HEADER: usize = 80;
const FACET: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StlError {
    /// Neither flavour of STL.
    NotAnStl,
    /// ASCII that ran out of vertices part way through a facet.
    TruncatedFacet,
    Io(String),
}

impl std::fmt::Display for StlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StlError::NotAnStl => f.write_str("not an STL file"),
            StlError::TruncatedFacet => f.write_str("the STL ends mid-facet"),
            StlError::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for StlError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    pub normal: Vec3,
    pub v: [Vec3; 3],
}

impl Triangle {
    /// The normal the winding implies, whatever the file claimed.
    pub fn geometric_normal(&self) -> Vec3 {
        (self.v[1] - self.v[0]).cross(self.v[2] - self.v[0])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub triangles: Vec<Triangle>,
    pub min: Vec3,
    pub max: Vec3,
}

impl Mesh {
    pub fn centre(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// The bounding box's size: millimetres, by the format's convention.
    pub fn size(&self) -> Vec3 {
        self.max - self.min
    }

    /// The bounding sphere's radius about the centre, so a model whose long axis runs
    /// diagonally still fills the view.
    pub fn radius(&self) -> f32 {
        let c = self.centre();
        let r = self
            .triangles
            .iter()
            .flat_map(|t| t.v)
            .map(|p| (p - c).length())
            .fold(0.0f32, f32::max);
        if r > 0.0 { r } else { 1.0 }
    }
}

pub fn load(path: &std::path::Path) -> Result<Mesh, StlError> {
    let bytes =
        std::fs::read(path).map_err(|e| StlError::Io(format!("{}: {e}", path.display())))?;
    parse(&bytes)
}

/// Either flavour, decided by size: some exporters write `solid` at the start of a binary file,
/// but a binary file's length is exactly fixed by its facet count, which an ASCII one's almost
/// never is.
pub fn parse(bytes: &[u8]) -> Result<Mesh, StlError> {
    match binary_count(bytes) {
        Some(n) => Ok(parse_binary(bytes, n)),
        None => parse_ascii(bytes),
    }
}

fn binary_count(bytes: &[u8]) -> Option<usize> {
    let count = u32::from_le_bytes(bytes.get(HEADER..HEADER + 4)?.try_into().ok()?) as usize;
    (bytes.len() == HEADER + 4 + count.checked_mul(FACET)?).then_some(count)
}

fn vec3_at(b: &[u8]) -> Vec3 {
    let f = |i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Vec3::new(f(0), f(4), f(8))
}

fn parse_binary(bytes: &[u8], count: usize) -> Mesh {
    let triangles = bytes[HEADER + 4..]
        .as_chunks::<FACET>()
        .0
        .iter()
        .take(count)
        .map(|r| Triangle {
            normal: vec3_at(&r[0..12]),
            v: [
                vec3_at(&r[12..24]),
                vec3_at(&r[24..36]),
                vec3_at(&r[36..48]),
            ],
        })
        .collect();
    finish(triangles)
}

fn parse_ascii(bytes: &[u8]) -> Result<Mesh, StlError> {
    let text = String::from_utf8_lossy(bytes);
    if !text.contains("facet") {
        return Err(StlError::NotAnStl);
    }
    let mut triangles = Vec::new();
    let mut normal = Vec3::default();
    let mut verts = [Vec3::default(); 3];
    let mut have = 0;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("facet normal") {
            normal = three_floats(rest).unwrap_or_default();
            have = 0;
        } else if let Some(rest) = line.strip_prefix("vertex") {
            if have >= 3 {
                continue; // a fourth vertex: ignored rather than corrupting the next facet
            }
            verts[have] = three_floats(rest).ok_or(StlError::NotAnStl)?;
            have += 1;
            if have == 3 {
                triangles.push(Triangle { normal, v: verts });
                have = 0;
            }
        }
    }
    if have != 0 {
        return Err(StlError::TruncatedFacet);
    }
    if triangles.is_empty() {
        return Err(StlError::NotAnStl);
    }
    Ok(finish(triangles))
}

fn three_floats(rest: &str) -> Option<Vec3> {
    let mut it = rest.split_whitespace().map(str::parse::<f32>);
    let (x, y, z) = (it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?);
    Some(Vec3::new(x, y, z))
}

/// Bounds, and normals the file got wrong: plenty of exporters write a zero or non-unit one, so
/// the winding stands in and everything is normalised for the shader to trust.
fn finish(mut triangles: Vec<Triangle>) -> Mesh {
    // An STL is arbitrary bytes: a NaN or infinite coordinate is a legal `f32`, and the
    // rasteriser's screen-bounds clamp turns NaN into the full width and height - so one such
    // triangle scans the whole canvas. Drop them before they reach it.
    triangles.retain(|t| {
        t.v.iter()
            .all(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
    });
    let mut min = Vec3::splat(f32::MAX);
    let mut max = Vec3::splat(-f32::MAX);
    for t in &mut triangles {
        for p in t.v {
            min = min.min(p);
            max = max.max(p);
        }
        if t.normal.length_sq() < 1e-12 {
            t.normal = t.geometric_normal();
        }
        t.normal = t.normal.normalize();
    }
    if triangles.is_empty() {
        min = Vec3::default();
        max = Vec3::default();
    }
    Mesh {
        triangles,
        min,
        max,
    }
}

/// A binary STL of `tris`, for tests and fixtures.
pub fn to_binary(tris: &[Triangle]) -> Vec<u8> {
    let mut out = vec![0u8; HEADER];
    out.extend((tris.len() as u32).to_le_bytes());
    for t in tris {
        for v in [t.normal, t.v[0], t.v[1], t.v[2]] {
            for c in [v.x, v.y, v.z] {
                out.extend(c.to_le_bytes());
            }
        }
        out.extend([0, 0]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASCII: &str = "solid test
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 1 0 0
      vertex 0 1 0
    endloop
  endfacet
  facet normal 0 0 1
    outer loop
      vertex 1 0 0
      vertex 1 1 0
      vertex 0 1 0
    endloop
  endfacet
endsolid test
";

    fn facet(i: f32) -> Triangle {
        Triangle {
            normal: Vec3::new(0.0, 0.0, 1.0),
            v: [Vec3::new(i, i * 2.0, i * 3.0); 3],
        }
    }

    #[test]
    fn ascii_stl_parses_into_facets_with_bounds() {
        let m = parse(ASCII.as_bytes()).unwrap();
        assert_eq!(m.triangles.len(), 2);
        assert_eq!((m.min.x, m.max.x, m.max.y, m.max.z), (0.0, 1.0, 1.0, 0.0));
        assert!((m.centre().x - 0.5).abs() < 1e-5);
        assert!((m.radius() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4);
        assert_eq!(m.size(), Vec3::new(1.0, 1.0, 0.0));
    }

    #[test]
    fn binary_stl_parses_even_when_its_header_says_solid() {
        let mut bytes = to_binary(&[facet(0.0), facet(1.0), facet(2.0)]);
        bytes[..5].copy_from_slice(b"solid");
        let m = parse(&bytes).unwrap();
        assert_eq!(m.triangles.len(), 3);
        assert_eq!((m.max.x, m.max.z), (2.0, 6.0));
        assert!((m.triangles[0].normal.z - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_cube_fixture_parses_as_binary() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/plugin-stl/fixtures/cube-binary.stl"
        );
        let m = load(std::path::Path::new(path)).unwrap();
        assert_eq!(m.triangles.len(), 12);
        let s = m.size();
        assert!(s.x > 0.0 && s.y > 0.0 && s.z > 0.0, "{s:?}");
    }

    #[test]
    fn a_zero_normal_is_replaced_by_the_winding() {
        let text = ASCII.replacen("facet normal 0 0 1", "facet normal 0 0 0", 1);
        let m = parse(text.as_bytes()).unwrap();
        assert!((m.triangles[0].normal.z - 1.0).abs() < 1e-5);
    }

    #[test]
    fn rubbish_and_a_truncated_facet_are_reported() {
        assert_eq!(parse(b""), Err(StlError::NotAnStl));
        assert_eq!(parse(b"hello there"), Err(StlError::NotAnStl));
        assert_eq!(parse(&[1, 2, 3]), Err(StlError::NotAnStl));
        let cut = "solid s\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nendloop\nendfacet\nendsolid s\n";
        assert_eq!(parse(cut.as_bytes()), Err(StlError::TruncatedFacet));
    }

    #[test]
    fn scientific_notation_and_negative_coordinates_parse() {
        let text = ASCII.replacen("vertex 0 0 0", "vertex -1.5e-2 0 0", 1);
        let m = parse(text.as_bytes()).unwrap();
        assert!((m.min.x + 0.015).abs() < 1e-6);
    }

    /// A file is arbitrary bytes: a NaN or infinite coordinate is a legal `f32`, and the
    /// rasteriser's box clamp would turn it into the whole screen. Such triangles are dropped.
    #[test]
    fn a_non_finite_coordinate_is_dropped_rather_than_drawn() {
        let mut tri = facet(0.0);
        tri.v = [Vec3::new(f32::NAN, 0.0, 0.0); 3];
        let bytes = to_binary(&[facet(1.0), tri]);
        let m = parse(&bytes).unwrap();
        assert_eq!(m.triangles.len(), 1, "the NaN triangle must be dropped");
        assert!(
            m.min.x.is_finite() && m.max.x.is_finite(),
            "{:?} {:?}",
            m.min,
            m.max
        );
    }
}
