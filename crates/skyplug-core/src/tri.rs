//! `.tri` files: the shapes a face can be pulled into (`FRTRI003`, the FaceGen format).
//!
//! A head part has up to three: one with a shape for each race, one for expressions (and the thin neck of a light body), and
//! one for the character creation screen's sliders and presets. Each shape says how far every vertex of the part's model
//! moves, in the model's own space and vertex order; [`crate::nif::Mesh::shift`] moves them.

use anyhow::{Context, Result, ensure};

const HEADER: usize = 64;

/// One named shape: how far each vertex moves at full strength.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub name: String,
    pub moves: Vec<[f32; 3]>,
}

/// The shapes of a `.tri` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tri {
    /// How many vertices the model has.
    pub vertices: usize,
    pub shapes: Vec<Shape>,
}

impl Tri {
    /// The first shape of this name (any case), as the game takes it: some files have a name twice.
    pub fn shape(&self, name: &str) -> Option<&Shape> {
        self.shapes.iter().find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// How far each vertex moves with these shapes at these strengths; shapes the file doesn't have move nothing.
    pub fn sum<'a>(&self, strengths: impl IntoIterator<Item = (&'a str, f32)>) -> Vec<[f32; 3]> {
        let mut out = vec![[0f32; 3]; self.vertices];
        for (name, strength) in strengths {
            let Some(shape) = self.shape(name) else { continue };
            for (o, m) in out.iter_mut().zip(&shape.moves) {
                for k in 0..3 {
                    o[k] += m[k] * strength;
                }
            }
        }
        out
    }
}

/// Read a `.tri` file.
pub fn parse(b: &[u8]) -> Result<Tri> {
    ensure!(b.len() >= HEADER && &b[..8] == b"FRTRI003", "not a FaceGen .tri file");
    let count = |i: usize| u32::from_le_bytes(b[8 + i * 4..12 + i * 4].try_into().unwrap()) as usize;
    let (vertices, triangles, quads, uvs, textured, shapes) = (count(0), count(1), count(2), count(5), count(6) & 1 != 0, count(7));
    ensure!(quads == 0 && count(3) == 0 && count(4) == 0, "quads and labels aren't supported");
    // The base vertices, the triangles, and the UVs with their own triangles; the model has all of these.
    let sizes = [Some(HEADER), vertices.checked_mul(12), triangles.checked_mul(12), if textured { uvs.checked_mul(8) } else { Some(0) }, if textured { triangles.checked_mul(12) } else { Some(0) }];
    let mut p = sizes.into_iter().try_fold(0usize, |sum, n| sum.checked_add(n?)).context("the counts are too large")?;
    ensure!(p <= b.len(), "the file is cut off");
    let mut tri = Tri { vertices, shapes: Vec::new() };
    let mut take = |n: usize| -> Result<&[u8]> {
        let end = p.checked_add(n).filter(|e| *e <= b.len()).context("the file is cut off")?;
        let bytes = &b[p..end];
        p = end;
        Ok(bytes)
    };
    for _ in 0..shapes {
        let len = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let name = take(len)?;
        let name = String::from_utf8_lossy(name.strip_suffix(&[0]).unwrap_or(name)).into_owned();
        let scale = f32::from_le_bytes(take(4)?.try_into().unwrap());
        let moves = take(vertices.checked_mul(6).context("the counts are too large")?)?
            .chunks_exact(6)
            .map(|v| [0, 2, 4].map(|k| f32::from(i16::from_le_bytes([v[k], v[k + 1]])) * scale))
            .collect();
        tri.shapes.push(Shape { name, moves });
    }
    Ok(tri)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> Vec<u8> {
        let mut b = b"FRTRI003".to_vec();
        for n in [2u32, 1, 0, 0, 0, 2, 1, 2, 0, 0, 0, 0, 0, 0] {
            b.extend(n.to_le_bytes());
        }
        b.extend([0; 2 * 12 + 12 + 2 * 8 + 12]);
        for (name, scale, moves) in [("NoseUp\0", 0.5f32, [0i16, 0, 2, 0, 0, 4]), ("NoseUp\0", 1.0, [9; 6])] {
            b.extend((name.len() as u32).to_le_bytes());
            b.extend(name.as_bytes());
            b.extend(scale.to_le_bytes());
            b.extend(moves.iter().flat_map(|m| m.to_le_bytes()));
        }
        b
    }

    #[test]
    fn shapes_are_read_and_summed_by_strength_and_the_first_of_a_name_counts() {
        let tri = parse(&file()).unwrap();
        assert_eq!((tri.vertices, tri.shapes.len()), (2, 2));
        assert_eq!(tri.sum([("noseup", 0.5), ("Nothing", 1.0)]), [[0.0, 0.0, 0.5], [0.0, 0.0, 1.0]]);
    }

    #[test]
    fn a_file_that_is_cut_off_or_lies_about_its_size_is_refused() {
        let whole = file();
        assert!(parse(&whole[..whole.len() - 1]).is_err());
        let mut lies = whole;
        lies[8..12].fill(0xFF);
        assert!(parse(&lies).is_err());
        assert!(parse(b"FRTRI003").is_err());
    }
}
