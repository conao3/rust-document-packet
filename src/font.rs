//! Fonts of text overlays: the built-in Helvetica and embedded TrueType subsets.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    io::Read,
    path::Path,
};

use lopdf::{Document, Object, ObjectId, Stream, StringFormat, dictionary};
use sha2::{Digest, Sha256};
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
    raw::TableProvider,
    string::StringId,
};
use subsetter::GlyphRemapper;

use crate::error::{Error, Result};

// OS/2 fsType: usage permissions, no subsetting, and bitmap embedding only.
const FS_TYPE_USAGE: u16 = 0x000f;
const FS_TYPE_RESTRICTED: u16 = 0x0002;
const FS_TYPE_NO_SUBSET_OR_OUTLINES: u16 = 0x0300;
const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;

/// Helvetica advance widths of ASCII `0x20` to `0x7E` in `WinAnsiEncoding`.
const HELVETICA_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

pub(crate) enum Font {
    /// Helvetica with the encoding of the font program.
    Helvetica,
    /// Helvetica with `WinAnsiEncoding`.
    HelveticaWinAnsi,
    TrueType(TrueTypeSubset),
}

/// A TrueType subset in which every used character has its own CID.
pub(crate) struct TrueTypeSubset {
    base_font: String,
    program: Vec<u8>,
    glyphs: BTreeMap<char, Glyph>,
    bounding_box: [i64; 4],
    ascent: i64,
    descent: i64,
    cap_height: i64,
    italic_angle: i64,
}

struct Glyph {
    cid: u16,
    gid: u16,
    width: i64,
}

fn escape_pdf_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

impl Font {
    /// The operand of `Tj` that shows `text`.
    pub(crate) fn show_operand(&self, text: &str) -> String {
        match self {
            Self::Helvetica | Self::HelveticaWinAnsi => format!("({})", escape_pdf_text(text)),
            Self::TrueType(subset) => {
                let codes = text
                    .chars()
                    .map(|character| format!("{:04X}", subset.glyphs[&character].cid))
                    .collect::<String>();
                format!("<{codes}>")
            }
        }
    }

    /// The advance of `text` for a font size of one.
    pub(crate) fn advance(&self, text: &str) -> f64 {
        let width: f64 = match self {
            Self::Helvetica | Self::HelveticaWinAnsi => text
                .bytes()
                .map(|byte| f64::from(HELVETICA_WIDTHS[usize::from(byte - b' ')]))
                .sum(),
            Self::TrueType(subset) => text
                .chars()
                .map(|character| subset.glyphs[&character].width as f64)
                .sum(),
        };
        width / 1000.0
    }

    pub(crate) fn install(&self, document: &mut Document) -> Result<ObjectId> {
        match self {
            Self::Helvetica => Ok(document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            })),
            Self::HelveticaWinAnsi => Ok(document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            })),
            Self::TrueType(subset) => subset.install(document),
        }
    }
}

impl TrueTypeSubset {
    /// Loads the glyphs of `characters` from a TrueType font file.
    pub(crate) fn load(path: &Path, characters: &BTreeSet<char>) -> Result<Self> {
        let mut data = Vec::new();
        fs::File::open(path)
            .and_then(|file| file.take(MAX_FONT_BYTES + 1).read_to_end(&mut data))
            .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
        if data.len() as u64 > MAX_FONT_BYTES {
            return Err(Error::target(format!(
                "{}: font exceeds maximum size of {MAX_FONT_BYTES} bytes",
                path.display()
            )));
        }
        Self::parse(&data, characters)
            .map_err(|error| Error::target(format!("{}: {error}", path.display())))
    }

    fn parse(data: &[u8], characters: &BTreeSet<char>) -> Result<Self> {
        let font = FontRef::from_index(data, 0)
            .map_err(|error| Error::target(format!("invalid TrueType font: {error}")))?;
        if font.glyf().is_err() {
            return Err(Error::target("font has no TrueType outlines (glyf table)"));
        }
        if font.os2().is_ok_and(|os2| {
            os2.fs_type() & FS_TYPE_USAGE == FS_TYPE_RESTRICTED
                || os2.fs_type() & FS_TYPE_NO_SUBSET_OR_OUTLINES != 0
        }) {
            return Err(Error::target("font license flags forbid subset embedding"));
        }
        let metrics = font.metrics(Size::unscaled(), LocationRef::default());
        let glyph_metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let charmap = font.charmap();
        if metrics.units_per_em == 0 {
            return Err(Error::target("invalid TrueType font: missing head table"));
        }
        let scale = |value: f32| {
            (f64::from(value) * 1000.0 / f64::from(metrics.units_per_em)).round() as i64
        };

        let mut remapper = GlyphRemapper::new();
        let mut glyphs = BTreeMap::new();
        for (index, &character) in characters.iter().enumerate() {
            let (glyph, gid) = charmap
                .map(character)
                .and_then(|glyph| Some((glyph, u16::try_from(glyph.to_u32()).ok()?)))
                .filter(|(_, gid)| *gid != 0)
                .ok_or_else(|| {
                    Error::target(format!(
                        "font has no glyph for U+{:04X}",
                        u32::from(character)
                    ))
                })?;
            let cid = u16::try_from(index + 1)
                .map_err(|_| Error::target("text uses too many different characters"))?;
            glyphs.insert(
                character,
                Glyph {
                    cid,
                    gid: remapper.remap(gid),
                    width: scale(glyph_metrics.advance_width(glyph).unwrap_or(0.0)),
                },
            );
        }
        let program = subsetter::subset(data, 0, &remapper)
            .map_err(|error| Error::target(format!("failed to subset font: {error}")))?;
        let name = font
            .localized_strings(StringId::POSTSCRIPT_NAME)
            .english_or_first()
            .map(|name| name.to_string())
            .unwrap_or_default()
            .chars()
            .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
            .collect::<String>();
        let tag = Sha256::digest(&program)
            .iter()
            .take(6)
            .map(|byte| char::from(b'A' + byte % 26))
            .collect::<String>();
        let bounds = metrics.bounds.unwrap_or_default();
        Ok(Self {
            base_font: format!("{tag}+{}", if name.is_empty() { "Font" } else { &name }),
            program,
            glyphs,
            bounding_box: [bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max].map(scale),
            ascent: scale(metrics.ascent),
            descent: scale(metrics.descent),
            cap_height: scale(metrics.cap_height.unwrap_or(metrics.ascent)),
            italic_angle: f64::from(metrics.italic_angle).round() as i64,
        })
    }

    fn to_unicode(&self) -> String {
        let mut cmap = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let entries = self.glyphs.iter().collect::<Vec<_>>();
        for chunk in entries.chunks(100) {
            writeln!(cmap, "{} beginbfchar", chunk.len()).expect("write to string");
            for (character, glyph) in chunk {
                let unicode = character
                    .encode_utf16(&mut [0; 2])
                    .iter()
                    .map(|unit| format!("{unit:04X}"))
                    .collect::<String>();
                writeln!(cmap, "<{:04X}> <{unicode}>", glyph.cid).expect("write to string");
            }
            cmap.push_str("endbfchar\n");
        }
        cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        cmap
    }

    fn install(&self, document: &mut Document) -> Result<ObjectId> {
        let mut add_stream = |dictionary, content| {
            let mut stream = Stream::new(dictionary, content);
            stream.compress().map_err(Error::target)?;
            Ok::<_, Error>(document.add_object(stream))
        };
        let program = add_stream(
            dictionary! { "Length1" => self.program.len() as i64 },
            self.program.clone(),
        )?;
        let cid_to_gid = std::iter::once(0)
            .chain(self.glyphs.values().map(|glyph| glyph.gid))
            .flat_map(u16::to_be_bytes)
            .collect();
        let cid_to_gid = add_stream(dictionary! {}, cid_to_gid)?;
        let to_unicode = add_stream(dictionary! {}, self.to_unicode().into_bytes())?;
        let descriptor = document.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => self.base_font.as_str(),
            // Symbolic
            "Flags" => 4,
            "FontBBox" => self.bounding_box.map(Object::Integer).to_vec(),
            "ItalicAngle" => self.italic_angle,
            "Ascent" => self.ascent,
            "Descent" => self.descent,
            "CapHeight" => self.cap_height,
            "StemV" => 80,
            "FontFile2" => program,
        });
        let widths = self
            .glyphs
            .values()
            .map(|glyph| Object::Integer(glyph.width))
            .collect::<Vec<_>>();
        let descendant = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => self.base_font.as_str(),
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::String(b"Adobe".to_vec(), StringFormat::Literal),
                "Ordering" => Object::String(b"Identity".to_vec(), StringFormat::Literal),
                "Supplement" => 0,
            },
            "FontDescriptor" => descriptor,
            "DW" => 1000,
            "W" => vec![Object::Integer(1), Object::Array(widths)],
            "CIDToGIDMap" => cid_to_gid,
        });
        Ok(document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => self.base_font.as_str(),
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![Object::Reference(descendant)],
            "ToUnicode" => to_unicode,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_fonts_that_forbid_embedding_or_lack_glyphs() {
        let data = include_bytes!("../tests/fixtures/boxes.ttf");
        let characters = BTreeSet::from(['A', '署']);
        let subset = TrueTypeSubset::parse(data, &characters).unwrap();
        assert!(subset.base_font.ends_with("+DocumentPacketBoxes"));
        assert_eq!(subset.glyphs[&'A'].cid, 1);
        assert_eq!(subset.glyphs[&'署'].width, 1000);

        let error = |data: &[u8], characters: &BTreeSet<char>| {
            TrueTypeSubset::parse(data, characters)
                .err()
                .unwrap()
                .to_string()
        };
        assert!(error(data, &BTreeSet::from(['Z'])).contains("U+005A"));
        assert!(error(b"not a font", &characters).contains("invalid TrueType font"));

        let os2 = FontRef::new(data)
            .unwrap()
            .table_directory()
            .table_records()
            .iter()
            .find(|record| record.tag() == skrifa::Tag::new(b"OS/2"))
            .unwrap()
            .offset() as usize;
        let mut restricted = data.to_vec();
        restricted[os2 + 9] = 2;
        assert!(error(&restricted, &characters).contains("forbid subset embedding"));
    }
}
