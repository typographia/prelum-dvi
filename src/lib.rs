//! M1: the DVI writer and reader.
//!
//! DVI is a 1979 encoding of "set this 8-bit character, move, draw a rule"
//! (docs/01-architecture.md).  It serialises the page's box list, not the
//! scene, which is what makes it the byte-comparable contract with pdftex.
//!
//! What is here: the preamble, one bop per page, the nodes of each page's
//! list, the postamble, and the font definitions — once where a page first
//! uses a font, and again in the postamble, where a reader that only scans
//! the tail looks for them.  The reader goes the other way, back to the items
//! a page sets and the places they land at, so that two files can be compared
//! page by page and item by item.
//!
//! What is not, in the writer: the movement stacks that let TeX reuse a
//! previous \down/\right with y0/z0/w0/x0 (tex.web:12075), so the same page
//! is a few bytes longer than pdftex's.  Colour, images and links have no DVI
//! form and are dropped.

pub mod read;

pub use read::{first_divergence, read, Divergence, Document, Item, Metrics, Page, ReadError};

use prelum_box::{is_running, Dimensions, GlueSetting, LeaderKind, Leaders, Node, Scaled, VList};

/// A font as the DVI file records it (fnt_def, tex.web:11980).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontDef {
    /// The file name, such as `cmr10`.
    pub name: Vec<u8>,
    /// The font area, usually empty.
    pub area: Vec<u8>,
    /// The TFM checksum, so that a viewer can tell two cmr10s apart.
    pub checksum: u32,
    /// The size the font is used at, in DVI units.
    pub scale: i32,
    /// The design size, in DVI units.
    pub design: i32,
}

/// Where the writer gets the fonts a page names.
pub trait FontTable {
    /// The definition of a font id, or None when it has no metrics.
    fn def(&self, font: u16) -> Option<FontDef>;
}

/// The DVI preamble's units: 25400000 / 473628672 = 1/65536 pt, so one DVI
/// unit is one scaled point (tex.web:12293).
const NUM: i32 = 25_400_000;
const DEN: i32 = 473_628_672;
const MAG: i32 = 1000;

/// Opcodes (tex.web:11800 and the sections that follow).
const SET1: u8 = 128;
const EOP: u8 = 140;
const BOP: u8 = 139;
const SET_RULE: u8 = 132;
const XXX1: u8 = 239;
const PUSH: u8 = 141;
const POP: u8 = 142;
const RIGHT1: u8 = 143;
const DOWN1: u8 = 157;
const FNT_NUM_0: u8 = 171;
const FNT1: u8 = 235;
const FNT_DEF1: u8 = 243;
const PRE: u8 = 247;
const POST: u8 = 248;
const POST_POST: u8 = 249;
const ID_BYTE: u8 = 2;

/// Write one page list as DVI.
///
/// `counts` are \count0 through \count9, which every bop records, one entry
/// per page: TeX reads them when the page is shipped (tex.web:12650).  A page
/// with no entry records zeros.  `comment` is the preamble's identification
/// string.
#[must_use]
pub fn write(
    pages: &[VList],
    fonts: &dyn FontTable,
    comment: &[u8],
    counts: &[[i32; 10]],
) -> Vec<u8> {
    let mut w = Writer::new(fonts);
    w.preamble(comment);
    let zero = [0i32; 10];
    for (index, page) in pages.iter().enumerate() {
        w.page(page, counts.get(index).unwrap_or(&zero));
    }
    w.postamble();
    w.out
}

struct Writer<'a> {
    out: Vec<u8>,
    fonts: &'a dyn FontTable,
    /// Which DVI font number each font id got, in order of first use.
    numbers: Vec<Option<u8>>,
    /// The font the file currently selects.
    current: Option<u8>,
    /// Where the file's reference point is, in scaled points.
    h: Scaled,
    v: Scaled,
    /// The reference point at each push, which a pop restores.
    saved: Vec<(Scaled, Scaled)>,
    /// The deepest push nesting the file reached.
    max_push: i32,
    push: i32,
    /// The largest page dimensions, for the postamble.
    max_v: Scaled,
    max_h: Scaled,
    /// The byte offset of the last bop, which the postamble points at.
    last_bop: i32,
    /// How many pages were written.
    page_count: i32,
}

impl<'a> Writer<'a> {
    fn new(fonts: &'a dyn FontTable) -> Writer<'a> {
        Writer {
            out: Vec::new(),
            fonts,
            numbers: Vec::new(),
            current: None,
            h: 0,
            v: 0,
            saved: Vec::new(),
            max_push: 0,
            push: 0,
            max_v: 0,
            max_h: 0,
            last_bop: -1,
            page_count: 0,
        }
    }

    fn preamble(&mut self, comment: &[u8]) {
        self.byte(PRE);
        self.byte(ID_BYTE);
        self.four(NUM);
        self.four(DEN);
        self.four(MAG);
        self.byte(u8::try_from(comment.len()).unwrap_or(255));
        self.out
            .extend_from_slice(&comment[..comment.len().min(255)]);
    }

    fn page(&mut self, page: &VList, counts: &[i32; 10]) {
        let at = i32::try_from(self.out.len()).unwrap_or(0);
        self.byte(BOP);
        for &c in counts {
            self.four(c);
        }
        // The pointer to the previous bop: -1 for the first page, as TeX
        // writes it (tex.web:12734).
        self.four(self.last_bop);
        self.last_bop = at;
        self.page_count += 1;

        self.max_v = self
            .max_v
            .max(page.dims.height.saturating_add(page.dims.depth));
        self.max_h = self.max_h.max(page.dims.width);

        self.push = 0;
        self.h = 0;
        self.v = 0;
        self.current = None;
        // Define the page's fonts before the page draws with them, so that a
        // definition never sits inside a pushed box.
        let mut used = Vec::new();
        collect_fonts(&page.list, &mut used);
        for font in used {
            self.number(font);
        }
        // The page's origin is its top-left corner.
        self.vlist(&page.list, 0, 0, page.setting, page.dims);
        self.byte(EOP);
    }

    fn postamble(&mut self) {
        let post_at = i32::try_from(self.out.len()).unwrap_or(0);
        self.byte(POST);
        self.four(self.last_bop);
        self.four(NUM);
        self.four(DEN);
        self.four(MAG);
        self.four(self.max_v);
        self.four(self.max_h);
        // The stack depth and the page count are two-byte values (tex.web:12720).
        self.two(self.max_push);
        self.two(self.page_count);
        // The postamble repeats the definition of every font the file used
        // (tex.web:12702), which is where a reader that only scans the tail
        // finds them.
        for font in 0..self.numbers.len() {
            self.define(u16::try_from(font).unwrap_or(0));
        }
        // post_post, then padding to a multiple of four bytes (tex.web:12730).
        self.byte(POST_POST);
        self.four(post_at);
        self.byte(ID_BYTE);
        // At least four signature bytes, then pad to a multiple of four
        // (tex.web:12750).
        self.out.extend_from_slice(&[223; 4]);
        while self.out.len() % 4 != 0 {
            self.byte(223);
        }
    }

    // ------------------------------------------------------------ nodes

    /// A vertical list: the cursor moves down, and every item starts at the
    /// top of the next one.
    fn vlist(
        &mut self,
        list: &[Node],
        x: Scaled,
        top: Scaled,
        setting: GlueSetting,
        dims: Dimensions,
    ) {
        let mut y = top;
        for node in list {
            match node {
                Node::HList(b) => {
                    let baseline = y.saturating_add(b.dims.height);
                    // A positive shift moves the box down (tex.web:21035).
                    self.move_to(x.saturating_add(b.shift), baseline);
                    self.push();
                    self.hlist(&b.list, x, baseline, b.setting, b.dims);
                    self.pop();
                    y = y.saturating_add(b.dims.height).saturating_add(b.dims.depth);
                }
                Node::VList(b) => {
                    self.move_to(x.saturating_add(b.shift), y);
                    self.push();
                    self.vlist(&b.list, x.saturating_add(b.shift), y, b.setting, b.dims);
                    self.pop();
                    y = y.saturating_add(b.dims.height).saturating_add(b.dims.depth);
                }
                Node::Rule(r) => {
                    let rule = resolve_rule(r.dims, dims);
                    let height = rule.height.saturating_add(rule.depth);
                    if height > 0 && rule.width > 0 {
                        // The rule's bottom sits on the baseline it would
                        // have had as a box (tex.web:12420).
                        self.move_to(x, y.saturating_add(rule.height));
                        self.byte(SET_RULE);
                        self.four(height);
                        self.four(rule.width);
                    }
                    y = y.saturating_add(height);
                }
                Node::Glue(g) => y = y.saturating_add(setting.width(*g)),
                Node::Special(s) => self.special(&s.text),
                Node::Leaders(l) => {
                    let height = setting.width(l.glue);
                    self.leader_copies(l, x, y, height, false);
                    y = y.saturating_add(height);
                }
                Node::Kern(w) => y = y.saturating_add(*w),
                Node::Penalty(_)
                | Node::Glyph(_)
                | Node::Ligature(_)
                | Node::Discretionary(_)
                // An insertion draws nothing where it sits; its material is
                // in \box<n> when the page fires (tex.web:19766).
                | Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_) => {}
            }
        }
    }

    /// A horizontal list: the cursor moves right along one baseline.
    fn hlist(
        &mut self,
        list: &[Node],
        x: Scaled,
        baseline: Scaled,
        setting: GlueSetting,
        dims: Dimensions,
    ) {
        let mut x = x;
        for node in list {
            match node {
                Node::Glyph(g) => {
                    self.move_to(x, baseline);
                    self.select(g.font);
                    self.character(g.ch, g.dims.width);
                    x = x.saturating_add(g.dims.width);
                }
                Node::Ligature(l) => {
                    self.move_to(x, baseline);
                    self.select(l.font);
                    self.character(l.ch, l.dims.width);
                    x = x.saturating_add(l.dims.width);
                }
                Node::HList(b) => {
                    let base = baseline.saturating_add(b.shift);
                    self.move_to(x, base);
                    self.push();
                    self.hlist(&b.list, x, base, b.setting, b.dims);
                    self.pop();
                    x = x.saturating_add(b.dims.width);
                }
                Node::VList(b) => {
                    let top = baseline
                        .saturating_add(b.shift)
                        .saturating_sub(b.dims.height);
                    self.move_to(x, top);
                    self.push();
                    self.vlist(&b.list, x, top, b.setting, b.dims);
                    self.pop();
                    x = x.saturating_add(b.dims.width);
                }
                Node::Rule(r) => {
                    let rule = resolve_rule(r.dims, dims);
                    let height = rule.height.saturating_add(rule.depth);
                    if height > 0 && rule.width > 0 {
                        // The reference point goes to the rule's bottom while
                        // it is drawn (tex.web:12420).
                        self.move_to(x, baseline.saturating_add(rule.depth));
                        self.byte(SET_RULE);
                        self.four(height);
                        self.four(rule.width);
                    }
                    x = x.saturating_add(rule.width);
                }
                Node::Glue(g) => x = x.saturating_add(setting.width(*g)),
                Node::Special(s) => self.special(&s.text),
                Node::Leaders(l) => {
                    let width = setting.width(l.glue);
                    self.leader_copies(l, x, baseline, width, true);
                    x = x.saturating_add(width);
                }
                Node::Kern(w) => x = x.saturating_add(*w),
                Node::Penalty(_)
                | Node::Discretionary(_)
                | Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_) => {}
            }
        }
    }

    // ----------------------------------------------------------- leaders

    /// Draw the copies a leader stands for (tex.web:22070).  The glue has
    /// already been stretched by the packer, so its final width says how
    /// much room the copies have; the kind says where the leftover goes.
    fn leader_copies(&mut self, l: &Leaders, x: Scaled, y: Scaled, room: Scaled, horizontal: bool) {
        let step = if horizontal {
            l.leader.dims().width
        } else {
            let d = l.leader.dims();
            d.height.saturating_add(d.depth)
        };
        // A pattern with no size would repeat forever, and TeX draws nothing
        // for it (tex.web:22080).
        if step <= 0 || room <= 0 {
            return;
        }
        let count = (room / step).max(0);
        if count == 0 {
            return;
        }
        let leftover = room.saturating_sub(count.saturating_mul(step));
        let (first, spacing) = match l.kind {
            LeaderKind::Normal => (0, step),
            LeaderKind::Centered => (leftover / 2, step),
            // The copies keep their size and the leftover is spread between
            // them, so the last one ends where the glue does.
            LeaderKind::Expanded => {
                if count == 1 {
                    (0, step)
                } else {
                    (0, step.saturating_add(leftover / (count - 1)))
                }
            }
        };
        for i in 0..count {
            let at = first.saturating_add(spacing.saturating_mul(i));
            self.leader_copy(&l.leader, x, y, at, horizontal);
        }
    }

    /// One copy of the pattern, placed |at| from the start of the glue.
    fn leader_copy(&mut self, leader: &Node, x: Scaled, y: Scaled, at: Scaled, horizontal: bool) {
        match leader {
            Node::HList(b) => {
                let base = if horizontal {
                    y.saturating_add(b.shift)
                } else {
                    y
                };
                let left = if horizontal { x.saturating_add(at) } else { x };
                self.move_to(left, base);
                self.push();
                self.hlist(&b.list, left, base, b.setting, b.dims);
                self.pop();
            }
            Node::VList(b) => {
                let left = if horizontal { x.saturating_add(at) } else { x };
                let top = if horizontal { y } else { y.saturating_add(at) };
                self.move_to(left, top);
                self.push();
                self.vlist(&b.list, left, top, b.setting, b.dims);
                self.pop();
            }
            Node::Rule(r) => {
                let rule = resolve_rule(r.dims, Dimensions::ZERO);
                let height = rule.height.saturating_add(rule.depth);
                if height > 0 && rule.width > 0 {
                    let left = if horizontal { x.saturating_add(at) } else { x };
                    let top = if horizontal {
                        y.saturating_sub(rule.height)
                    } else {
                        y.saturating_add(at)
                    };
                    self.move_to(left, top);
                    self.byte(SET_RULE);
                    self.four(height);
                    self.four(rule.width);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ output

    /// Move the reference point to an absolute position.
    fn move_to(&mut self, x: Scaled, y: Scaled) {
        if y != self.v {
            let by = y - self.v;
            self.movement(DOWN1, by);
            self.v = y;
        }
        if x != self.h {
            let by = x - self.h;
            self.movement(RIGHT1, by);
            self.h = x;
        }
    }

    /// A right or down command of the narrowest width that holds the value
    /// (tex.web:12150).
    fn movement(&mut self, op: u8, amount: Scaled) {
        let (width, op) = if (-128..128).contains(&amount) {
            (1, op)
        } else if (-32_768..32_768).contains(&amount) {
            (2, op + 1)
        } else if (-8_388_608..8_388_608).contains(&amount) {
            (3, op + 2)
        } else {
            (4, op + 3)
        };
        self.byte(op);
        for i in (0..width).rev() {
            self.byte(((amount >> (8 * i)) & 0xff) as u8);
        }
    }

    /// A whatsit: an `xxx` opcode, as narrow as the length allows
    /// (tex.web:11990).  Nothing is drawn and the cursor stays put.
    fn special(&mut self, bytes: &[u8]) {
        let n = bytes.len();
        if n == 0 {
            return;
        }
        let width = if n < 0x100 {
            1
        } else if n < 0x1_0000 {
            2
        } else if n < 0x100_0000 {
            3
        } else {
            4
        };
        self.byte(XXX1 + width - 1);
        for i in (0..width).rev() {
            self.byte(((n >> (8 * i)) & 0xff) as u8);
        }
        self.out.extend_from_slice(bytes);
    }

    /// Set one character and advance the reference point by its width: the
    /// viewer does the same, so the next movement has to be measured from
    /// where the character left it (tex.web:11840).
    fn character(&mut self, ch: u32, width: Scaled) {
        if ch < 128 {
            self.byte(ch as u8);
        } else {
            self.byte(SET1);
            self.byte((ch & 0xff) as u8);
        }
        self.h = self.h.saturating_add(width);
    }

    fn select(&mut self, font: u16) {
        let n = self.number(font);
        if self.current == Some(n) {
            return;
        }
        if n < 64 {
            self.byte(FNT_NUM_0 + n);
        } else {
            self.byte(FNT1);
            self.byte(n);
        }
        self.current = Some(n);
    }

    /// The DVI number of a font, defining it the first time it is used.
    fn number(&mut self, font: u16) -> u8 {
        let at = usize::from(font);
        if self.numbers.len() <= at {
            self.numbers.resize(at + 1, None);
        }
        if let Some(n) = self.numbers[at] {
            return n;
        }
        let n = u8::try_from(self.numbers.iter().flatten().count()).unwrap_or(0);
        self.numbers[at] = Some(n);
        self.define(font);
        n
    }

    /// The fnt_def of a font this file has numbered, if it has metrics.
    fn define(&mut self, font: u16) {
        let n = match self.numbers.get(usize::from(font)).copied().flatten() {
            Some(n) => n,
            None => return,
        };
        if let Some(def) = self.fonts.def(font) {
            self.byte(FNT_DEF1);
            self.byte(n);
            self.four(def.checksum as i32);
            self.four(def.scale);
            self.four(def.design);
            self.byte(u8::try_from(def.area.len()).unwrap_or(0));
            self.byte(u8::try_from(def.name.len()).unwrap_or(0));
            self.out.extend_from_slice(&def.area);
            self.out.extend_from_slice(&def.name);
        }
    }

    fn push(&mut self) {
        self.byte(PUSH);
        self.saved.push((self.h, self.v));
        self.push += 1;
        self.max_push = self.max_push.max(self.push);
    }

    fn pop(&mut self) {
        self.byte(POP);
        if let Some((h, v)) = self.saved.pop() {
            self.h = h;
            self.v = v;
        }
        self.push -= 1;
    }

    fn byte(&mut self, b: u8) {
        self.out.push(b);
    }

    fn four(&mut self, v: i32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    fn two(&mut self, v: i32) {
        self.out.extend_from_slice(&(v as i16).to_be_bytes());
    }
}

/// Every font a list draws with, in first-use order.
fn collect_fonts(list: &[Node], out: &mut Vec<u16>) {
    for node in list {
        match node {
            Node::Glyph(g) => {
                if !out.contains(&g.font) {
                    out.push(g.font);
                }
            }
            Node::Ligature(l) => {
                if !out.contains(&l.font) {
                    out.push(l.font);
                }
            }
            Node::HList(b) => collect_fonts(&b.list, out),
            Node::VList(b) => collect_fonts(&b.list, out),
            Node::Discretionary(d) => {
                collect_fonts(&d.pre, out);
                collect_fonts(&d.post, out);
                collect_fonts(&d.replace, out);
            }
            // The copies draw with whatever the pattern draws with.
            Node::Leaders(l) => collect_fonts(std::slice::from_ref(&l.leader), out),
            Node::Glue(_)
            | Node::Kern(_)
            | Node::Penalty(_)
            | Node::Rule(_)
            | Node::Ins(_)
            | Node::Mark(_)
            | Node::Adjust(_)
            | Node::Write(_)
            | Node::Special(_) => {}
        }
    }
}

/// A running dimension takes the box's (tex.web:12418).
fn resolve_rule(rule: Dimensions, box_dims: Dimensions) -> Dimensions {
    let pick = |value: Scaled, of_box: Scaled| {
        if is_running(value) {
            of_box
        } else {
            value
        }
    };
    Dimensions::new(
        pick(rule.width, box_dims.width),
        pick(rule.height, box_dims.height),
        pick(rule.depth, box_dims.depth),
    )
}
