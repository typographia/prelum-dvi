//! The DVI reader: a file back into the items it sets.
//!
//! DVI has no boxes.  It is a flat stream of "put this character here, move
//! there, draw a rule", and the box structure of the page is gone.  So the
//! reader does not invent boxes: it returns, for each page, the items the
//! page sets and the place each one lands at.  That is exactly what a
//! divergence needs — the page and the item — and it is also the only
//! reading of a DVI that does not guess.
//!
//! The one thing a DVI does not record is how wide a character is:
//! `set_char` means "set this character and advance by its width", and the
//! width lives in the font's metrics.  Hence [`Metrics`]: the reader cannot
//! place the second character of a word without them.
//!
//! What is here: the preamble, bop/eop, the movements (including the w/x/y/z
//! registers and the `w0`/`x0`/`y0`/`z0` commands that reuse them), set_char
//! and put, set_rule and put_rule, the font definitions and selections, and
//! `xxx` specials, which are skipped because nothing in a special is
//! comparable.  What is not: `fnt_def` areas beyond the name, and the
//! postamble's page list, which only a reader that seeks backwards would need.

use crate::FontDef;

/// Where the reader gets the width of a character, since DVI does not record
/// it.
///
/// The font is named rather than numbered because the file defines its fonts
/// as it goes: by the time a character is set, the reader has already read
/// the definition the number refers to.
pub trait Metrics {
    /// The width of `ch` in the font named `name` used at `size`, in scaled
    /// points.  The size is the DVI unit the fnt_def recorded, so a font used
    /// at another size is not confused with its design size.
    fn width(&self, name: &[u8], size: i32, ch: u32) -> Option<i32>;
}

/// One thing a page sets, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// A character: the font it was set in, its code, and the reference
    /// point it was set at.
    Glyph { font: u8, ch: u32, h: i32, v: i32 },
    /// A rule: its reference point is the bottom-left corner, as `set_rule`
    /// draws it upwards from the cursor (tex.web:12420).
    Rule {
        h: i32,
        v: i32,
        width: i32,
        height: i32,
    },
}

/// One page of a DVI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// \count0 through \count9, as the bop recorded them.
    pub counts: [i32; 10],
    /// What the page sets, in the order it sets it.
    pub items: Vec<Item>,
}

/// A DVI file, read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    /// The preamble's comment.
    pub comment: Vec<u8>,
    /// The fonts the file defines, by DVI number: an entry is None when the
    /// file never defined that number.
    pub fonts: Vec<Option<FontDef>>,
    /// The pages, in order.
    pub pages: Vec<Page>,
}

/// Where two documents first disagree.
///
/// A character is compared by the name of the font it was set in, not by its
/// DVI number: the number is whatever the file assigned, and two files that
/// set the same page may number cmr10 differently (pdftex takes the format's
/// id, a fresh writer counts from zero).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divergence {
    /// The page number, from zero.
    pub page: usize,
    /// The item number on that page, from zero.
    pub item: usize,
    /// What the first document has there, if anything.
    pub ours: Option<Item>,
    /// What the second has there, if anything.
    pub theirs: Option<Item>,
}

/// Why a file could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The file does not begin with a preamble, or its units are not the
    /// ones a DVI uses.
    NotDvi,
    /// The file ended in the middle of an item.
    Truncated,
    /// An opcode with no meaning here.
    UnknownOpcode(u8),
    /// A character whose width the metrics do not have, so the cursor cannot
    /// be advanced past it.
    NoWidth { font: Vec<u8>, ch: u32 },
    /// A character before any font was selected.
    NoFont,
    /// A selection of a font number the file never defined.
    UndefinedFont(u8),
    /// A page or a postamble that never ended.
    Unterminated,
}

impl core::fmt::Display for ReadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ReadError::NotDvi => write!(f, "not a DVI file"),
            ReadError::Truncated => write!(f, "the file ends in the middle of an item"),
            ReadError::UnknownOpcode(op) => write!(f, "unknown opcode {op}"),
            ReadError::NoWidth { font, ch } => write!(
                f,
                "no width for character {ch} of font {}",
                String::from_utf8_lossy(font)
            ),
            ReadError::NoFont => write!(f, "a character before any font was selected"),
            ReadError::UndefinedFont(id) => write!(f, "font {id} is selected but never defined"),
            ReadError::Unterminated => write!(f, "the file has no postamble"),
        }
    }
}

impl std::error::Error for ReadError {}

/// Read a DVI file back into its pages.
pub fn read(bytes: &[u8], metrics: &dyn Metrics) -> Result<Document, ReadError> {
    Reader::new(bytes, metrics).document()
}

/// The first page and item where two documents differ, or None when they set
/// the same items in the same places.
#[must_use]
pub fn first_divergence(ours: &Document, theirs: &Document) -> Option<Divergence> {
    for page in 0..ours.pages.len().max(theirs.pages.len()) {
        let a = ours.pages.get(page).map(|p| p.items.as_slice());
        let b = theirs.pages.get(page).map(|p| p.items.as_slice());
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) => (a, b),
            (a, b) => {
                return Some(Divergence {
                    page,
                    item: 0,
                    ours: a.and_then(|items| items.first().copied()),
                    theirs: b.and_then(|items| items.first().copied()),
                })
            }
        };
        for item in 0..a.len().max(b.len()) {
            let left = a.get(item).copied();
            let right = b.get(item).copied();
            if !same_item(ours, theirs, left, right) {
                return Some(Divergence {
                    page,
                    item,
                    ours: left,
                    theirs: right,
                });
            }
        }
    }
    None
}

/// Whether two items set the same thing in the same place.  Glyphs agree
/// when their font *names* agree, because the numbers are the file's own.
fn same_item(ours: &Document, theirs: &Document, left: Option<Item>, right: Option<Item>) -> bool {
    match (left, right) {
        (
            Some(Item::Glyph {
                font: a,
                ch: ca,
                h: ha,
                v: va,
            }),
            Some(Item::Glyph {
                font: b,
                ch: cb,
                h: hb,
                v: vb,
            }),
        ) => ca == cb && ha == hb && va == vb && ours.font_name(a) == theirs.font_name(b),
        (left, right) => left == right,
    }
}

impl Document {
    /// The name of a DVI font number, if the file defined it.
    fn font_name(&self, number: u8) -> Option<&[u8]> {
        self.fonts
            .get(number as usize)?
            .as_ref()
            .map(|font| font.name.as_slice())
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    metrics: &'a dyn Metrics,
    /// The reference point.
    h: i32,
    v: i32,
    /// The spacing registers.  Only w1..w4 set `w` and only y1..y4 set `y`:
    /// a `right` or a `down` moves without touching them (dvitype.web:521).
    w: i32,
    x: i32,
    y: i32,
    z: i32,
    /// What a push saved: the position and all four registers, which a pop
    /// restores (dvitype.web:499).  TeX's writer relies on that, because it
    /// forgets the movements inside a box when the box ends (tex.web:12233).
    saved: Vec<(i32, i32, i32, i32, i32, i32)>,
    fonts: Vec<Option<FontDef>>,
    current: Option<u8>,
    page: Option<Page>,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], metrics: &'a dyn Metrics) -> Reader<'a> {
        Reader {
            bytes,
            at: 0,
            metrics,
            h: 0,
            v: 0,
            w: 0,
            x: 0,
            y: 0,
            z: 0,
            saved: Vec::new(),
            fonts: Vec::new(),
            current: None,
            page: None,
        }
    }

    fn document(mut self) -> Result<Document, ReadError> {
        let comment = self.preamble()?;
        let mut pages = Vec::new();
        loop {
            let op = self.byte()?;
            match op {
                139 => {
                    // bop: ten counters and a pointer to the previous page.
                    let mut counts = [0; 10];
                    for count in &mut counts {
                        *count = self.quantity(4)?;
                    }
                    let _previous = self.quantity(4)?;
                    self.h = 0;
                    self.v = 0;
                    self.w = 0;
                    self.x = 0;
                    self.y = 0;
                    self.z = 0;
                    self.saved.clear();
                    self.page = Some(Page {
                        counts,
                        items: Vec::new(),
                    });
                }
                140 => {
                    // eop
                    match self.page.take() {
                        Some(page) => pages.push(page),
                        None => return Err(ReadError::Unterminated),
                    }
                }
                248 => break, // post: the pages are done.
                249 => break, // post_post, for a file with no postamble.
                _ => self.item(op)?,
            }
        }
        Ok(Document {
            comment,
            fonts: self.fonts,
            pages,
        })
    }

    fn preamble(&mut self) -> Result<Vec<u8>, ReadError> {
        if self.byte()? != 247 {
            return Err(ReadError::NotDvi);
        }
        let _id = self.byte()?;
        let num = self.quantity(4)?;
        let den = self.quantity(4)?;
        let _mag = self.quantity(4)?;
        // The units a DVI is in, so that a file in another unit cannot be
        // compared with ours item for item.
        if num != 25_400_000 || den != 473_628_672 {
            return Err(ReadError::NotDvi);
        }
        let length = usize::from(self.byte()?);
        Ok(self.take(length)?.to_vec())
    }

    /// One opcode that sets or moves something.
    fn item(&mut self, op: u8) -> Result<(), ReadError> {
        match op {
            0..=127 => self.set_glyph(u32::from(op))?,
            128..=131 => {
                let width = usize::from(op - 127);
                let ch = self.unsigned(width)?;
                self.set_glyph(ch)?;
            }
            132 => {
                let height = self.quantity(4)?;
                let width = self.quantity(4)?;
                let (h, v) = (self.h, self.v);
                self.push_item(Item::Rule {
                    h,
                    v,
                    width,
                    height,
                });
            }
            133..=136 => {
                // put: set the character, but do not advance the cursor.
                let width = usize::from(op - 132);
                let ch = self.unsigned(width)?;
                self.place(ch)?;
            }
            137 => {
                // put_rule: like set_rule, but the cursor stays.
                let height = self.quantity(4)?;
                let width = self.quantity(4)?;
                let (h, v) = (self.h, self.v);
                self.push_item(Item::Rule {
                    h,
                    v,
                    width,
                    height,
                });
            }
            138 => {} // nop
            141 => {
                // push: the position and the four registers (dvitype.web:499).
                self.saved
                    .push((self.h, self.v, self.w, self.x, self.y, self.z));
            }
            142 => {
                // pop
                if let Some((h, v, w, x, y, z)) = self.saved.pop() {
                    self.h = h;
                    self.v = v;
                    self.w = w;
                    self.x = x;
                    self.y = y;
                    self.z = z;
                }
            }
            143..=146 => {
                // right1..right4 move by the operand; they do not set w.
                let width = usize::from(op - 142);
                self.h += self.quantity(width)?;
            }
            147..=151 => {
                // w0..w4: move by w, and w stays.
                if op > 147 {
                    self.w = self.quantity(usize::from(op - 147))?;
                }
                self.h += self.w;
            }
            152..=156 => {
                // x0..x4
                if op > 152 {
                    self.x = self.quantity(usize::from(op - 152))?;
                }
                self.h += self.x;
            }
            157..=160 => {
                // down1..down4 move by the operand; they do not set y.
                let width = usize::from(op - 156);
                self.v += self.quantity(width)?;
            }
            161..=165 => {
                // y0..y4
                if op > 161 {
                    self.y = self.quantity(usize::from(op - 161))?;
                }
                self.v += self.y;
            }
            166..=170 => {
                // z0..z4
                if op > 166 {
                    self.z = self.quantity(usize::from(op - 166))?;
                }
                self.v += self.z;
            }
            171..=234 => self.current = Some(op - 171),
            235..=238 => {
                let width = usize::from(op - 234);
                self.current =
                    Some(u8::try_from(self.unsigned(width)?).map_err(|_| ReadError::NotDvi)?);
            }
            239..=242 => {
                // xxx1..xxx4: a special, which has nothing comparable in it.
                let width = usize::from(op - 238);
                let length =
                    usize::try_from(self.unsigned(width)?).map_err(|_| ReadError::NotDvi)?;
                self.take(length)?;
            }
            243..=246 => self.font_def(usize::from(op - 242))?,
            other => return Err(ReadError::UnknownOpcode(other)),
        }
        Ok(())
    }

    /// A character at the reference point, without moving it.
    fn place(&mut self, ch: u32) -> Result<(), ReadError> {
        let font = self.current.ok_or(ReadError::NoFont)?;
        let (h, v) = (self.h, self.v);
        self.push_item(Item::Glyph { font, ch, h, v });
        Ok(())
    }

    /// A character at the reference point, then the reference point moved
    /// past it by the font's width.
    fn set_glyph(&mut self, ch: u32) -> Result<(), ReadError> {
        let font = self.current.ok_or(ReadError::NoFont)?;
        self.place(ch)?;
        let (name, size) = match self.fonts.get(usize::from(font)).and_then(Option::as_ref) {
            Some(def) => (def.name.clone(), def.scale),
            None => return Err(ReadError::UndefinedFont(font)),
        };
        let width = self
            .metrics
            .width(&name, size, ch)
            .ok_or(ReadError::NoWidth { font: name, ch })?;
        self.h += width;
        Ok(())
    }

    fn font_def(&mut self, width: usize) -> Result<(), ReadError> {
        let id = u8::try_from(self.unsigned(width)?).map_err(|_| ReadError::NotDvi)?;
        let checksum = self.quantity(4)? as u32;
        let scale = self.quantity(4)?;
        let design = self.quantity(4)?;
        let area = usize::from(self.byte()?);
        let name = usize::from(self.byte()?);
        let _area = self.take(area)?.to_vec();
        let name = self.take(name)?.to_vec();
        let def = FontDef {
            name,
            area: Vec::new(),
            checksum,
            scale,
            design,
            letterspace_shift: 0,
            letterspace_delta: 0,
        };
        let at = usize::from(id);
        if self.fonts.len() <= at {
            self.fonts.resize(at + 1, None);
        }
        self.fonts[at] = Some(def);
        Ok(())
    }

    fn push_item(&mut self, item: Item) {
        if let Some(page) = &mut self.page {
            page.items.push(item);
        }
    }

    /// A signed quantity of one to four bytes.
    fn quantity(&mut self, width: usize) -> Result<i32, ReadError> {
        let bytes = self.take(width)?;
        let mut value: i64 = 0;
        for &byte in bytes {
            value = (value << 8) | i64::from(byte);
        }
        let shift = 64 - 8 * i32::try_from(width).map_err(|_| ReadError::Truncated)?;
        Ok(((value << shift) >> shift) as i32)
    }

    /// An unsigned quantity: the character codes of `set1`..`set4`, the
    /// length of a `xxx` and the ids of `fnt` and `fnt_def` are unsigned
    /// bytes, and a length of 200 is not `-56` (`dvitype.web:307`).
    fn unsigned(&mut self, width: usize) -> Result<u32, ReadError> {
        let mut value: u32 = 0;
        for &byte in self.take(width)? {
            value = (value << 8) | u32::from(byte);
        }
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8, ReadError> {
        let byte = *self.bytes.get(self.at).ok_or(ReadError::Truncated)?;
        self.at += 1;
        Ok(byte)
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], ReadError> {
        let end = self.at.checked_add(length).ok_or(ReadError::Truncated)?;
        let bytes = self.bytes.get(self.at..end).ok_or(ReadError::Truncated)?;
        self.at = end;
        Ok(bytes)
    }
}
