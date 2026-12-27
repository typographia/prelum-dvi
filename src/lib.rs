//! M1: the DVI writer and reader.
//!
//! DVI is a 1979 encoding of "set this 8-bit character, move, draw a rule"
//! (docs/01-architecture.md).  It serialises the page's box list, not the
//! scene, which is what makes it the byte-comparable contract with pdftex.
//!
//! What is here: the preamble, one bop per page, the nodes of each page's
//! list, the postamble, and the font definitions — once where the file first
//! draws with a font, inside whatever box that happens in (tex.web:12383),
//! and again in the postamble, where a reader that only scans the tail looks
//! for them.  The reader goes the other way, back to the items a page sets
//! and the places they land at, so that two files can be compared page by
//! page and item by item.
//!
//! The writer keeps two positions, as tex.web does: `cur_h`/`cur_v` where
//! TeX's model has the reference point, and `dvi_h`/`dvi_v` where a reader
//! thinks it is (tex.web:12261).  A movement is written only when the two
//! disagree, and the movement stacks let it reuse an earlier command with
//! `y0`/`z0`/`w0`/`x0`, rewriting that command to `y1`/`z1`/`w1`/`x1` in
//! place while it is still in the buffer (tex.web:12075).  That is why the
//! file is as short as pdftex's, and why a box that draws nothing leaves no
//! `push`/`pop` pair behind (tex.web:11965).
//!
//! There is a second encoding.  XDV is the same file with an id byte of 7,
//! native font definitions in place of fnt_def, and 'set_glyphs' in place of
//! the character opcodes (xetex.web:13890-13933): 'write_as' chooses it, and
//! 'write' is the DVI case.  XDV is what a 16-bit glyph id needs, because
//! 'set1' has room for one byte.
//!
//! What is not, in the writer: pdftex's font numbers, which come from the
//! format while a fresh writer numbers fonts in order of first use, so the
//! two files cannot be compared byte for byte; colour, images and links,
//! which have no DVI form and are dropped.

pub mod read;

pub use read::{first_divergence, read, Divergence, Document, Item, Metrics, Page, ReadError};

use prelum_box::{is_running, Dimensions, GlueSetting, LeaderKind, Leaders, Node, Running, Scaled};

/// A font as a DVI-family file records it: fnt_def in DVI (tex.web:11980),
/// define_native_font in XDV (xetex.web:13890).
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
    /// How far each glyph is moved right inside its box (a letterspaced
    /// font's half-space), in scaled points; zero for an ordinary font.
    pub letterspace_shift: Scaled,
    /// How much wider each glyph is than its metric file says, in scaled
    /// points; zero for an ordinary font.
    pub letterspace_delta: Scaled,
}

/// Where the writer gets the fonts a page names.
pub trait FontTable {
    /// The definition of a font id, or None when it has no metrics.
    fn def(&self, font: u16) -> Option<FontDef>;

    /// Whether this font is a XeTeX native (OpenType) font in XDV.
    ///
    /// XDV carries both ordinary DVI `fnt_def`/`set_char` for TFM fonts and
    /// `define_native_font`/`set_glyphs` for native fonts (xetex.web:13890).
    /// The default is a TFM font; OpenType fonts override this to true.
    fn native_font(&self, _font: u16) -> bool {
        false
    }
}

/// The DVI preamble's units: 25400000 / 473628672 = 1/65536 pt, so one DVI
/// unit is one scaled point (tex.web:12293).
const NUM: i32 = 25_400_000;
const DEN: i32 = 473_628_672;
const MAG: i32 = 1000;

/// The shipout parameters a DVI-family file records or applies to its pages.
///
/// TeX takes `\mag` into the preamble/postamble and offsets every page by
/// `\hoffset`/`\voffset` (tex.web:12289, 12737).  The defaults reproduce the
/// historical writer behaviour for callers that do not have eqtb at hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DviParameters {
    /// The DVI magnification (`\mag`), normally 1000.
    pub mag: i32,
    /// The horizontal page origin (`\hoffset`), in scaled points.
    pub h_offset: Scaled,
    /// The vertical page origin (`\voffset`), in scaled points.
    pub v_offset: Scaled,
}

impl Default for DviParameters {
    fn default() -> Self {
        Self {
            mag: MAG,
            h_offset: 0,
            v_offset: 0,
        }
    }
}

/// Opcodes (tex.web:11800 and the sections that follow).
const SET1: u8 = 128;
const SET_RULE: u8 = 132;
const PUT_RULE: u8 = 137;
const BOP: u8 = 139;
const EOP: u8 = 140;
const PUSH: u8 = 141;
const POP: u8 = 142;
const RIGHT1: u8 = 143;
const DOWN1: u8 = 157;
const XXX1: u8 = 239;
const FNT_NUM_0: u8 = 171;
const FNT1: u8 = 235;
const FNT_DEF1: u8 = 243;
const PRE: u8 = 247;
const POST: u8 = 248;
const POST_POST: u8 = 249;

/// The XDV additions (xetex.web:13931-13933).  'set_glyphs' carries a 16-bit
/// glyph id where DVI's 'set1' has room for one byte; 'define_native_font'
/// names the font file instead of a TFM, and its font number is four bytes.
const DEFINE_NATIVE_FONT: u8 = 252;
const SET_GLYPHS: u8 = 253;
const SET_TEXT_AND_GLYPHS: u8 = 254;

/// The preamble's format id: TeX82 writes 2, XeTeX 7 (xetex.web:13953).
const DVI_ID: u8 = 2;
const XDV_ID: u8 = 7;

/// Which of the two DVI-family encodings to write.
///
/// The opcodes up to 251 are the same; XDV adds native font definitions and
/// 16-bit glyph runs (xetex.web:13890-13933).  A file's id byte tells a reader
/// which one it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DviFormat {
    /// TeX82 DVI: TFM fonts, 8-bit characters.
    Dvi,
    /// XeTeX XDV: native fonts, 16-bit glyph ids.
    Xdv,
}

/// The distance from a `down`/`right` opcode to the matching `y`/`z` (or
/// `w`/`x`) opcode.  The command codes have convenient arithmetic
/// properties (tex.web:12069): `down1+4 == y0`, `down1+5 == y1`,
/// `down1+9 == z0`, `down1+10 == z1`, and `right1` differs from `down1` by
/// exactly the same offsets.
const Y0_OFF: u8 = 4;
const Y1_OFF: u8 = 5;
const Z0_OFF: u8 = 9;
const Z1_OFF: u8 = 10;

/// What a movement command may still become (tex.web:12119).
const Y_HERE: u8 = 1;
const Z_HERE: u8 = 2;
const YZ_OK: u8 = 3;
const Y_OK: u8 = 4;
const Z_OK: u8 = 5;
const D_FIXED: u8 = 6;

/// The search states, multiples of six so that they add to an `info`
/// (tex.web:12184).
const NONE_SEEN: u8 = 0;
const Y_SEEN: u8 = 6;
const Z_SEEN: u8 = 12;

/// tex.web writes the DVI through a double buffer, half at a time, and a
/// movement whose byte has left the buffer can no longer be rewritten
/// (tex.web:11900).  The file is assembled in memory here, but the same two
/// counters decide which bytes are still editable.
///
/// The size is 800 in tex.web, but `tex.ch` turns it into a bound variable
/// and TeX Live's `texmf.cnf` sets it to 16384, so that is the number the
/// reference pdftex runs with.  It is observable: a document that repeats a
/// movement more than a buffer apart gets two commands instead of a `y0`
/// reuse.
const DVI_BUF_SIZE: i32 = 16_384;
const HALF_BUF: i32 = DVI_BUF_SIZE / 2;

/// Write the shipped pages as DVI.
///
/// `counts` are \count0 through \count9, which every bop records, one entry
/// per page: TeX reads them when the page is shipped (tex.web:12650).  A page
/// with no entry records zeros.  `comment` is the preamble's identification
/// string.
///
/// A page is an hbox or a vbox: `ship_out` takes either and calls the matching
/// list routine (tex.web:12738), so `\shipout\hbox{x}` is a legal page and its
/// commands come from `hlist_out`, not `vlist_out`.
#[must_use]
pub fn write(
    pages: &[Node],
    fonts: &dyn FontTable,
    comment: &[u8],
    counts: &[[i32; 10]],
) -> Vec<u8> {
    write_as(DviFormat::Dvi, pages, fonts, comment, counts)
}

/// Write the shipped pages as DVI or XDV.
///
/// XDV differs in three places: the preamble's id byte, the native font
/// definitions, and the glyph runs (xetex.web:13890-13933).  Everything else
/// -- bop, rules, movements, specials, postamble -- is the same file.
#[must_use]
pub fn write_as(
    format: DviFormat,
    pages: &[Node],
    fonts: &dyn FontTable,
    comment: &[u8],
    counts: &[[i32; 10]],
) -> Vec<u8> {
    write_as_with_parameters(
        format,
        pages,
        fonts,
        comment,
        counts,
        DviParameters::default(),
    )
}

/// The same as [`write_as`], with explicit `\mag`/`\hoffset`/`\voffset`.
#[must_use]
pub fn write_as_with_parameters(
    format: DviFormat,
    pages: &[Node],
    fonts: &dyn FontTable,
    comment: &[u8],
    counts: &[[i32; 10]],
    parameters: DviParameters,
) -> Vec<u8> {
    write_as_with_problems_and_parameters(format, pages, fonts, comment, counts, parameters).0
}

/// The same as [`write_as`], with the unmatched direction-directive counts
/// the walk met (e-TeX's `\endL or \endR problem` report, `etex.ch:3979`).
#[must_use]
pub fn write_as_with_problems(
    format: DviFormat,
    pages: &[Node],
    fonts: &dyn FontTable,
    comment: &[u8],
    counts: &[[i32; 10]],
) -> (Vec<u8>, prelum_box::direction::LrProblems) {
    write_as_with_problems_and_parameters(
        format,
        pages,
        fonts,
        comment,
        counts,
        DviParameters::default(),
    )
}

/// The same as [`write_as_with_problems`], with explicit shipout parameters.
#[must_use]
pub fn write_as_with_problems_and_parameters(
    format: DviFormat,
    pages: &[Node],
    fonts: &dyn FontTable,
    comment: &[u8],
    counts: &[[i32; 10]],
    parameters: DviParameters,
) -> (Vec<u8>, prelum_box::direction::LrProblems) {
    let mut w = Writer::new(fonts, format, parameters);
    w.preamble(comment);
    let zero = [0i32; 10];
    for (index, page) in pages.iter().enumerate() {
        w.page(page, counts.get(index).unwrap_or(&zero));
    }
    w.postamble();
    (w.out, w.problems)
}

/// One entry in the down or right stack (tex.web:12050).
#[derive(Clone, Copy)]
struct Movement {
    /// The amount of motion.
    width: Scaled,
    /// The byte the command starts at, which is where a later movement
    /// rewrites it (tex.web:12078).
    location: usize,
    /// What the command may still become.
    info: u8,
}

struct Writer<'a> {
    out: Vec<u8>,
    fonts: &'a dyn FontTable,
    /// Which DVI-family format is being written.
    format: DviFormat,
    /// Magnification and page origin offsets applied at shipout.
    parameters: DviParameters,
    /// Which font number each font id got, in order of first use.  DVI's
    /// fnt_def1 has one byte and XDV's native definition four, but both are
    /// read from this one table, so a file with more than 256 fonts numbers
    /// past 255 instead of wrapping (the bug that used to be here).
    numbers: Vec<Option<u32>>,
    /// The font the file currently selects.
    current: Option<u32>,
    /// Where TeX's model has the reference point.
    cur_h: Scaled,
    cur_v: Scaled,
    /// Where a DVI reader thinks the reference point is (tex.web:12284).
    dvi_h: Scaled,
    dvi_v: Scaled,
    /// The depth of `hlist_out`/`vlist_out` nesting, -1 between pages
    /// (tex.web:12287).
    cur_s: i32,
    /// The movements a later one may reuse, newest last (tex.web:12061).
    down: Vec<Movement>,
    right: Vec<Movement>,
    /// tex.web's output buffer: `ptr` bytes of the current half are
    /// written, `limit` is where that half ends, and `gone` counts the
    /// bytes that have left it (tex.web:11900).
    ptr: i32,
    limit: i32,
    gone: usize,
    /// The deepest push nesting the file reached.
    max_push: i32,
    /// The largest page dimensions, for the postamble.
    max_v: Scaled,
    max_h: Scaled,
    /// The byte offset of the last bop, which the postamble points at.
    last_bop: i32,
    /// How many pages were written.
    page_count: i32,
    /// Unmatched direction directives met while writing the pages.
    problems: prelum_box::direction::LrProblems,
    /// The letterspace amounts of each source font id: `None` until the
    /// table is asked, `Some(None)` for an ordinary font.
    spacing: Vec<Option<Option<(Scaled, Scaled)>>>,
}

impl<'a> Writer<'a> {
    fn new(fonts: &'a dyn FontTable, format: DviFormat, parameters: DviParameters) -> Writer<'a> {
        Writer {
            out: Vec::new(),
            fonts,
            format,
            parameters,
            numbers: Vec::new(),
            current: None,
            cur_h: 0,
            cur_v: 0,
            dvi_h: 0,
            dvi_v: 0,
            cur_s: -1,
            down: Vec::new(),
            right: Vec::new(),
            ptr: 0,
            limit: DVI_BUF_SIZE,
            gone: 0,
            max_push: 0,
            max_v: 0,
            max_h: 0,
            last_bop: -1,
            page_count: 0,
            problems: prelum_box::direction::LrProblems::default(),
            spacing: Vec::new(),
        }
    }

    fn preamble(&mut self, comment: &[u8]) {
        self.byte(PRE);
        self.byte(match self.format {
            DviFormat::Dvi => DVI_ID,
            DviFormat::Xdv => XDV_ID,
        });
        self.four(NUM);
        self.four(DEN);
        self.four(self.parameters.mag);
        self.byte(u8::try_from(comment.len()).unwrap_or(255));
        self.bytes(&comment[..comment.len().min(255)]);
    }

    fn page(&mut self, page: &Node, counts: &[i32; 10]) {
        // `ship_out` is called with a box; anything else is a caller bug, not
        // a page with nothing in it, so it is not silently written as empty.
        let (list, setting, dims, vertical) = match page {
            Node::VList(b) => (&b.list, b.setting, b.dims, true),
            Node::HList(b) => (&b.list, b.setting, b.dims, false),
            _ => {
                debug_assert!(false, "a page must be an hbox or a vbox");
                return;
            }
        };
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

        // `@<Initialize variables as |ship_out| begins@>` (tex.web:12289):
        // the reader starts at the origin and the nesting at -1, so the
        // page's own box is level zero and writes no push.
        self.dvi_h = 0;
        self.dvi_v = 0;
        self.cur_h = self.parameters.h_offset;
        self.cur_s = -1;
        self.current = None;
        // `cur_v:=height(p)+v_offset` (tex.web:12737); vlist_out takes the
        // height off again to reach the top edge, hlist_out uses it as is.
        self.cur_v = dims.height.saturating_add(self.parameters.v_offset);
        self.max_v = self
            .max_v
            .max(self.cur_v.saturating_add(dims.depth));
        self.max_h = self
            .max_h
            .max(self.cur_h.saturating_add(dims.width));
        if vertical {
            self.vlist_out(list, setting, dims);
        } else {
            self.hlist_out(list, setting, dims);
        }
        self.byte(EOP);
        self.cur_s = -1;
    }

    fn postamble(&mut self) {
        let post_at = i32::try_from(self.out.len()).unwrap_or(0);
        self.byte(POST);
        self.four(self.last_bop);
        self.four(NUM);
        self.four(DEN);
        self.four(self.parameters.mag);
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
        self.byte(match self.format {
            DviFormat::Dvi => DVI_ID,
            DviFormat::Xdv => XDV_ID,
        });
        // At least four signature bytes, then pad to a multiple of four
        // (tex.web:12750).
        self.bytes(&[223; 4]);
        while self.out.len() % 4 != 0 {
            self.byte(223);
        }
    }

    // ------------------------------------------------------------ lists

    /// `hlist_out` (tex.web:12330): set the box's nodes along one baseline.
    fn hlist_out(&mut self, list: &[Node], setting: GlueSetting, dims: Dimensions) {
        let Some(placement) = prelum_box::direction::place(list, setting, self.cur_h, dims)
        else {
            self.hlist_out_flat(list, setting, dims);
            return;
        };
        self.problems.add(placement.problems);
        self.cur_s += 1;
        if self.cur_s > 0 {
            self.byte(PUSH);
        }
        let save_loc = self.out.len();
        self.max_push = self.max_push.max(self.cur_s);
        let base_line = self.cur_v;
        let left_edge = self.cur_h;
        for (index, node) in list.iter().enumerate() {
            self.cur_h = placement.xs[index];
            let advance = placement.advances[index];
            match node {
                Node::Glyph(g) => self.glyph_in_hlist(g.font, g.ch, g.dims.width),
                Node::Ligature(l) => self.glyph_in_hlist(l.font, l.ch, l.dims.width),
                Node::Word(w) => {
                    self.synch_h();
                    self.synch_v();
                    self.select(w.font);
                    self.native_word(w);
                    self.cur_h = self.cur_h.saturating_add(w.dims.width);
                    self.dvi_h = self.cur_h;
                }
                Node::HList(b) => {
                    self.box_in_hlist(&b.list, b.dims, b.shift, b.setting, false, base_line);
                }
                Node::VList(b) => {
                    self.box_in_hlist(&b.list, b.dims, b.shift, b.setting, true, base_line);
                }
                Node::Rule(r) => {
                    let rule = prelum_box::resolve_rule(r.dims, dims);
                    if r.empty {
                        self.cur_h = self.cur_h.saturating_add(rule.width);
                    } else {
                        self.rule_in_hlist(rule, base_line);
                    }
                }
                Node::Special(s) => self.special(&s.text),
                Node::Leaders(l) => {
                    self.leaders_in_hlist(l, advance, dims, base_line, left_edge);
                }
                Node::Glue(_)
                | Node::Kern(_)
                | Node::Math(_)
                | Node::Penalty(_)
                | Node::Discretionary(_)
                | Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_)
                | Node::Dir(_) => {}
            }
        }
        self.prune_movements(save_loc);
        if self.cur_s > 0 {
            self.dvi_pop(save_loc);
        }
        self.cur_s -= 1;
        self.cur_h = left_edge.saturating_add(dims.width);
    }

    fn hlist_out_flat(&mut self, list: &[Node], setting: GlueSetting, dims: Dimensions) {
        self.cur_s += 1;
        if self.cur_s > 0 {
            self.byte(PUSH);
        }
        let save_loc = self.out.len();
        self.max_push = self.max_push.max(self.cur_s);
        let base_line = self.cur_v;
        let left_edge = self.cur_h;
        // `cur_g:=0; cur_glue:=0` (tex.web:12348): the glue of this list is
        // rounded as a running total.
        let mut running = Running::default();
        for node in list {
            match node {
                Node::Glyph(g) => self.glyph_in_hlist(g.font, g.ch, g.dims.width),
                Node::Ligature(l) => self.glyph_in_hlist(l.font, l.ch, l.dims.width),
                Node::Word(w) => {
                    self.synch_h();
                    self.synch_v();
                    self.select(w.font);
                    self.native_word(w);
                    self.cur_h = self.cur_h.saturating_add(w.dims.width);
                    self.dvi_h = self.cur_h;
                }
                Node::HList(b) => {
                    self.box_in_hlist(&b.list, b.dims, b.shift, b.setting, false, base_line);
                }
                Node::VList(b) => {
                    self.box_in_hlist(&b.list, b.dims, b.shift, b.setting, true, base_line);
                }
                Node::Rule(r) => {
                    let rule = prelum_box::resolve_rule(r.dims, dims);
                    if r.empty {
                        self.cur_h = self.cur_h.saturating_add(rule.width);
                    } else {
                        self.rule_in_hlist(rule, base_line);
                    }
                }
                Node::Glue(g) => {
                    self.cur_h = self.cur_h.saturating_add(setting.advance(*g, &mut running));
                }
                Node::Special(s) => self.special(&s.text),
                Node::Leaders(l) => {
                    let room = setting.advance(l.glue, &mut running);
                    // The leaders routine leaves the cursor at the end of the
                    // glue, because tex.web jumps to `next_p` and skips the
                    // `move_past` that would add the width again (tex.web:12477).
                    self.leaders_in_hlist(l, room, dims, base_line, left_edge);
                }
                // `kern_node,math_node: cur_h:=cur_h+width(p)`
                // (tex.web:12401): a formula's boundary takes
                // `\mathsurround`'s room and writes nothing.
                Node::Kern(w) => self.cur_h = self.cur_h.saturating_add(*w),
                Node::Math(m) => self.cur_h = self.cur_h.saturating_add(m.width),
                Node::Penalty(_)
                | Node::Discretionary(_)
                | Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_)
                // A direction directive writes nothing of its own: the
                // direction-aware walk around this one decides the order.
                | Node::Dir(_) => {}
            }
        }
        self.prune_movements(save_loc);
        if self.cur_s > 0 {
            self.dvi_pop(save_loc);
        }
        self.cur_s -= 1;
    }

    /// `vlist_out` (tex.web:12526): stack the box's nodes down one column.
    fn vlist_out(&mut self, list: &[Node], setting: GlueSetting, dims: Dimensions) {
        self.cur_s += 1;
        if self.cur_s > 0 {
            self.byte(PUSH);
        }
        let save_loc = self.out.len();
        self.max_push = self.max_push.max(self.cur_s);
        let left_edge = self.cur_h;
        self.cur_v = self.cur_v.saturating_sub(dims.height);
        let top_edge = self.cur_v;
        let mut running = Running::default();
        for node in list {
            match node {
                Node::HList(b) => {
                    self.box_in_vlist(&b.list, b.dims, b.shift, b.setting, false, left_edge);
                }
                Node::VList(b) => {
                    self.box_in_vlist(&b.list, b.dims, b.shift, b.setting, true, left_edge);
                }
                Node::Rule(r) => {
                    // Only the width is running in a vlist rule; its height
                    // and depth are the rule's own (tex.web:12598).
                    let width = if is_running(r.dims.width) {
                        dims.width
                    } else {
                        r.dims.width
                    };
                    if r.empty {
                        self.cur_v = self
                            .cur_v
                            .saturating_add(r.dims.height.saturating_add(r.dims.depth));
                    } else {
                        self.rule_in_vlist(Dimensions::new(width, r.dims.height, r.dims.depth));
                    }
                }
                Node::Glue(g) => {
                    self.cur_v = self.cur_v.saturating_add(setting.advance(*g, &mut running));
                }
                Node::Special(s) => self.special(&s.text),
                Node::Leaders(l) => {
                    let room = setting.advance(l.glue, &mut running);
                    self.leaders_in_vlist(l, room, dims, left_edge, top_edge);
                }
                Node::Kern(w) => self.cur_v = self.cur_v.saturating_add(*w),
                // An insertion draws nothing where it sits; its material is
                // in \box<n> when the page fires (tex.web:19766).
                Node::Penalty(_)
                | Node::Glyph(_)
                | Node::Ligature(_)
                | Node::Word(_)
                | Node::Discretionary(_)
                | Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_)
                | Node::Math(_)
                | Node::Dir(_) => {}
            }
        }
        self.prune_movements(save_loc);
        if self.cur_s > 0 {
            self.dvi_pop(save_loc);
        }
        self.cur_s -= 1;
    }

    /// `@<Output a box in an hlist@>` (tex.web:12411).
    fn box_in_hlist(
        &mut self,
        list: &[Node],
        dims: Dimensions,
        shift: Scaled,
        setting: GlueSetting,
        vertical: bool,
        base_line: Scaled,
    ) {
        // A box with nothing in it only advances the cursor; TeX never
        // pushes it, so there is no pop to cancel either.
        if list.is_empty() {
            self.cur_h = self.cur_h.saturating_add(dims.width);
            return;
        }
        let save_h = self.dvi_h;
        let save_v = self.dvi_v;
        self.cur_v = base_line.saturating_add(shift);
        let edge = self.cur_h;
        if vertical {
            self.vlist_out(list, setting, dims);
        } else {
            self.hlist_out(list, setting, dims);
        }
        self.dvi_h = save_h;
        self.dvi_v = save_v;
        self.cur_h = edge.saturating_add(dims.width);
        self.cur_v = base_line;
    }

    /// `@<Output a box in a vlist@>` (tex.web:12586).
    fn box_in_vlist(
        &mut self,
        list: &[Node],
        dims: Dimensions,
        shift: Scaled,
        setting: GlueSetting,
        vertical: bool,
        left_edge: Scaled,
    ) {
        if list.is_empty() {
            self.cur_v = self
                .cur_v
                .saturating_add(dims.height)
                .saturating_add(dims.depth);
            return;
        }
        self.cur_v = self.cur_v.saturating_add(dims.height);
        self.synch_v();
        let save_h = self.dvi_h;
        let save_v = self.dvi_v;
        self.cur_h = left_edge.saturating_add(shift);
        if vertical {
            self.vlist_out(list, setting, dims);
        } else {
            self.hlist_out(list, setting, dims);
        }
        self.dvi_h = save_h;
        self.dvi_v = save_v;
        self.cur_v = save_v.saturating_add(dims.depth);
        self.cur_h = left_edge;
    }

    /// One character at |cur_h|.  An ordinary font advances the cursor by
    /// the character's width.  A letterspaced font's glyph is shifted right
    /// by half its extra width and the reader's original glyph width is
    /// kept, so the movement between glyphs carries the rest
    /// (pdftex.web:17724-17793 emits the same packet through a virtual
    /// font).
    fn glyph_in_hlist(&mut self, font: u16, ch: u32, width: Scaled) {
        let native = self.is_native(font);
        if let Some((shift, delta)) = self.letterspace_of(font) {
            let box_x = self.cur_h;
            let original = width.saturating_sub(delta);
            self.cur_h = box_x.saturating_add(shift);
            self.synch_h();
            self.synch_v();
            self.select(font);
            self.character(ch, original, native);
            self.dvi_h = self.cur_h;
            self.cur_h = box_x.saturating_add(width);
        } else {
            self.synch_h();
            self.synch_v();
            self.select(font);
            self.character(ch, width, native);
            self.dvi_h = self.cur_h;
        }
    }

    /// Whether the current format and font want XDV's native opcodes.
    fn is_native(&self, font: u16) -> bool {
        self.format == DviFormat::Xdv && self.fonts.native_font(font)
    }

    /// The letterspace `(shift, delta)` of a source font, cached per id.
    fn letterspace_of(&mut self, font: u16) -> Option<(Scaled, Scaled)> {
        let at = usize::from(font);
        if self.spacing.len() <= at {
            self.spacing.resize(at + 1, None);
        }
        if let Some(slot) = self.spacing[at] {
            slot
        } else {
            let value = self.fonts.def(font).and_then(|def| {
                let pair = (def.letterspace_shift, def.letterspace_delta);
                (pair.0 != 0 || pair.1 != 0).then_some(pair)
            });
            self.spacing[at] = Some(value);
            value
        }
    }

    /// `@<Output a rule in an hlist@>` (tex.web:12421).
    fn rule_in_hlist(&mut self, rule: Dimensions, base_line: Scaled) {
        let thickness = rule.height.saturating_add(rule.depth);
        if thickness > 0 && rule.width > 0 {
            self.synch_h();
            self.cur_v = base_line.saturating_add(rule.depth);
            self.synch_v();
            self.byte(SET_RULE);
            self.four(thickness);
            self.four(rule.width);
            self.cur_v = base_line;
            // set_rule moves the reader's reference point; TeX's own cursor
            // is advanced by the same amount below.
            self.dvi_h = self.dvi_h.saturating_add(rule.width);
        }
        self.cur_h = self.cur_h.saturating_add(rule.width);
    }

    /// `@<Output a rule in a vlist@>` (tex.web:12597).
    fn rule_in_vlist(&mut self, rule: Dimensions) {
        let thickness = rule.height.saturating_add(rule.depth);
        self.cur_v = self.cur_v.saturating_add(thickness);
        if thickness > 0 && rule.width > 0 {
            self.synch_h();
            self.synch_v();
            // put_rule leaves the reference point alone, which is what a
            // vertical rule needs: the cursor has already moved past it.
            self.byte(PUT_RULE);
            self.four(thickness);
            self.four(rule.width);
        }
    }

    // ----------------------------------------------------------- leaders

    /// `@<Output leaders in an hlist@>` (tex.web:12462).
    fn leaders_in_hlist(
        &mut self,
        l: &Leaders,
        room: Scaled,
        dims: Dimensions,
        base_line: Scaled,
        left_edge: Scaled,
    ) {
        if let Node::Rule(r) = &*l.leader {
            // A rule pattern is one rule as wide as the glue, not a row of
            // copies (tex.web:12464).
            let rule = prelum_box::resolve_rule(r.dims, dims);
            let thickness = rule.height.saturating_add(rule.depth);
            if !r.empty && thickness > 0 && room > 0 {
                self.synch_h();
                self.cur_v = base_line.saturating_add(rule.depth);
                self.synch_v();
                self.byte(SET_RULE);
                self.four(thickness);
                self.four(room);
                self.cur_v = base_line;
                self.dvi_h = self.dvi_h.saturating_add(room);
            }
            self.cur_h = self.cur_h.saturating_add(room);
            return;
        }
        let step = l.leader.dims().width;
        // A pattern with no size would repeat forever, and TeX draws nothing
        // for it (tex.web:12469).
        if step <= 0 || room <= 0 {
            self.cur_h = self.cur_h.saturating_add(room);
            return;
        }
        // TeX adds ten units to the room to compensate for the rounding of
        // the glue, then takes them off again at the end (tex.web:12470).
        let space = room.saturating_add(10);
        let edge = self.cur_h.saturating_add(space);
        let mut lx = 0;
        match l.kind {
            LeaderKind::Normal => {
                let save = self.cur_h;
                let copies = self.cur_h.saturating_sub(left_edge) / step;
                self.cur_h = left_edge.saturating_add(step.saturating_mul(copies));
                if self.cur_h < save {
                    self.cur_h = self.cur_h.saturating_add(step);
                }
            }
            LeaderKind::Global => {
                let save = self.cur_h;
                let anchor = self.parameters.h_offset;
                let copies = self.cur_h.saturating_sub(anchor) / step;
                self.cur_h = anchor.saturating_add(step.saturating_mul(copies));
                if self.cur_h < save {
                    self.cur_h = self.cur_h.saturating_add(step);
                }
            }
            LeaderKind::Centered => {
                let leftover = space % step;
                self.cur_h = self.cur_h.saturating_add(leftover / 2);
            }
            // The copies keep their size and the leftover is spread between
            // them, so the last one ends where the glue does.
            LeaderKind::Expanded => {
                let copies = space / step;
                let leftover = space % step;
                lx = leftover / (copies + 1);
                self.cur_h = self
                    .cur_h
                    .saturating_add((leftover - (copies - 1) * lx) / 2);
            }
        }
        while self.cur_h.saturating_add(step) <= edge {
            self.copy_in_hlist(&l.leader, base_line);
            self.cur_h = self.dvi_h.saturating_add(step).saturating_add(lx);
        }
        self.cur_h = edge.saturating_sub(10);
    }

    /// `@<Output leaders in a vlist@>` (tex.web:12631).
    fn leaders_in_vlist(
        &mut self,
        l: &Leaders,
        room: Scaled,
        dims: Dimensions,
        left_edge: Scaled,
        top_edge: Scaled,
    ) {
        if let Node::Rule(r) = &*l.leader {
            // The glue's width is the rule's height, and the rule's own
            // width is the thickness across (tex.web:12633).  `fin_rule`
            // moves `cur_v` past the rule before it puts it, and a `put_rule`
            // grows upward from the current point, so the rule covers the
            // glue only if the cursor is at the end (tex.web:12601).
            let width = if is_running(r.dims.width) {
                dims.width
            } else {
                r.dims.width
            };
            self.cur_v = self.cur_v.saturating_add(room);
            if !r.empty && room > 0 && width > 0 {
                self.synch_h();
                self.synch_v();
                self.byte(PUT_RULE);
                self.four(room);
                self.four(width);
            }
            return;
        }
        let d = l.leader.dims();
        let step = d.height.saturating_add(d.depth);
        if step <= 0 || room <= 0 {
            self.cur_v = self.cur_v.saturating_add(room);
            return;
        }
        let space = room.saturating_add(10);
        let edge = self.cur_v.saturating_add(space);
        let mut lx = 0;
        match l.kind {
            LeaderKind::Normal => {
                let save = self.cur_v;
                let copies = self.cur_v.saturating_sub(top_edge) / step;
                self.cur_v = top_edge.saturating_add(step.saturating_mul(copies));
                if self.cur_v < save {
                    self.cur_v = self.cur_v.saturating_add(step);
                }
            }
            LeaderKind::Global => {
                let save = self.cur_v;
                let anchor = self.parameters.v_offset;
                let copies = self.cur_v.saturating_sub(anchor) / step;
                self.cur_v = anchor.saturating_add(step.saturating_mul(copies));
                if self.cur_v < save {
                    self.cur_v = self.cur_v.saturating_add(step);
                }
            }
            LeaderKind::Centered => {
                let leftover = space % step;
                self.cur_v = self.cur_v.saturating_add(leftover / 2);
            }
            LeaderKind::Expanded => {
                let copies = space / step;
                let leftover = space % step;
                lx = leftover / (copies + 1);
                self.cur_v = self
                    .cur_v
                    .saturating_add((leftover - (copies - 1) * lx) / 2);
            }
        }
        while self.cur_v.saturating_add(step) <= edge {
            self.copy_in_vlist(&l.leader, left_edge, step, lx);
        }
        self.cur_v = edge.saturating_sub(10);
    }

    /// `@<Output a leader box at |cur_h|, ...@>` (tex.web:12514).
    fn copy_in_hlist(&mut self, leader: &Node, base_line: Scaled) {
        let Some((list, dims, shift, setting, vertical)) = leader_box(leader) else {
            return;
        };
        // The vertical motion is synchronized first, as TeX does, so that a
        // page's opcodes come out in the same order as pdftex's.
        self.cur_v = base_line.saturating_add(shift);
        self.synch_v();
        let save_v = self.dvi_v;
        self.synch_h();
        let save_h = self.dvi_h;
        if vertical {
            self.vlist_out(list, setting, dims);
        } else {
            self.hlist_out(list, setting, dims);
        }
        self.dvi_v = save_v;
        self.dvi_h = save_h;
        self.cur_v = base_line;
    }

    /// `@<Output a leader box at |cur_v|, ...@>` (tex.web:12667).
    fn copy_in_vlist(&mut self, leader: &Node, left_edge: Scaled, step: Scaled, lx: Scaled) {
        let Some((list, dims, shift, setting, vertical)) = leader_box(leader) else {
            return;
        };
        self.cur_h = left_edge.saturating_add(shift);
        self.synch_h();
        let save_h = self.dvi_h;
        self.cur_v = self.cur_v.saturating_add(dims.height);
        self.synch_v();
        let save_v = self.dvi_v;
        if vertical {
            self.vlist_out(list, setting, dims);
        } else {
            self.hlist_out(list, setting, dims);
        }
        self.dvi_v = save_v;
        self.dvi_h = save_h;
        self.cur_h = left_edge;
        self.cur_v = save_v
            .saturating_sub(dims.height)
            .saturating_add(step)
            .saturating_add(lx);
    }

    // -------------------------------------------------------- movements

    /// `synch_h` (tex.web:12276): bring the reader's position to TeX's.
    fn synch_h(&mut self) {
        if self.cur_h != self.dvi_h {
            let by = self.cur_h.saturating_sub(self.dvi_h);
            self.movement(by, RIGHT1);
            self.dvi_h = self.cur_h;
        }
    }

    /// `synch_v` (tex.web:12279).
    fn synch_v(&mut self) {
        if self.cur_v != self.dvi_v {
            let by = self.cur_v.saturating_sub(self.dvi_v);
            self.movement(by, DOWN1);
            self.dvi_v = self.cur_v;
        }
    }

    /// `movement` (tex.web:12072): write a right or down command, reusing an
    /// earlier one of the same width when the stacks allow it.
    fn movement(&mut self, w: Scaled, o: u8) {
        let location = self.out.len();
        let reuse;
        {
            let stack = if o == DOWN1 {
                &mut self.down
            } else {
                &mut self.right
            };
            stack.push(Movement {
                width: w,
                location,
                info: YZ_OK,
            });
            let q = stack.len() - 1;
            // `@<Look at the other stack entries until deciding...@>`
            // (tex.web:12188).
            let mut mstate = NONE_SEEN;
            let mut found = None;
            let mut p = q;
            while p > 0 {
                p -= 1;
                let entry = stack[p];
                if entry.width == w {
                    // `@<Consider a node with matching width...@>`
                    // (tex.web:12207).
                    let case = mstate + entry.info;
                    let as_y = case == NONE_SEEN + YZ_OK
                        || case == NONE_SEEN + Y_OK
                        || case == Z_SEEN + YZ_OK
                        || case == Z_SEEN + Y_OK;
                    let as_z =
                        case == NONE_SEEN + Z_OK || case == Y_SEEN + YZ_OK || case == Y_SEEN + Z_OK;
                    let hit = case == NONE_SEEN + Y_HERE
                        || case == NONE_SEEN + Z_HERE
                        || case == Y_SEEN + Z_HERE
                        || case == Z_SEEN + Y_HERE;
                    if as_y || as_z {
                        // A byte that has left the buffer can no longer be
                        // rewritten (tex.web:12210).
                        if entry.location < self.gone {
                            break;
                        }
                        // `@<Change buffered instruction to |y|...@>`
                        self.out[entry.location] += if as_y { Y1_OFF } else { Z1_OFF };
                        stack[p].info = if as_y { Y_HERE } else { Z_HERE };
                        found = Some(p);
                        break;
                    }
                    if hit {
                        found = Some(p);
                        break;
                    }
                } else {
                    let case = mstate + entry.info;
                    if case == NONE_SEEN + Y_HERE {
                        mstate = Y_SEEN;
                    } else if case == NONE_SEEN + Z_HERE {
                        mstate = Z_SEEN;
                    } else if case == Y_SEEN + Z_HERE || case == Z_SEEN + Y_HERE {
                        // Two different kinds of command lie in between, so
                        // no single y or z can stand for both.
                        break;
                    }
                }
            }
            reuse = match found {
                Some(p) => {
                    // `@<Generate a |y0| or |z0| command...@>` (tex.web:12131).
                    let info = stack[p].info;
                    stack[q].info = info;
                    let y = info == Y_HERE;
                    let mut i = q;
                    while i > p + 1 {
                        i -= 1;
                        let entry = &mut stack[i];
                        if entry.info == YZ_OK {
                            entry.info = if y { Z_OK } else { Y_OK };
                        } else if (y && entry.info == Y_OK) || (!y && entry.info == Z_OK) {
                            entry.info = D_FIXED;
                        }
                    }
                    Some(o + if y { Y0_OFF } else { Z0_OFF })
                }
                None => None,
            };
        }
        match reuse {
            Some(op) => self.byte(op),
            None => self.down_or_right(w, o),
        }
    }

    /// `@<Generate a |down| or |right| command for |w|@>` (tex.web:12155):
    /// the narrowest command that holds the value.
    fn down_or_right(&mut self, w: Scaled, o: u8) {
        // `movement` (tex.web:12161) chooses by `abs(w)`: a move of exactly
        // -32768 is three bytes wide, not two, because the test is
        // `abs(w)>=32768` and not `w>=-32768`.
        let (width, op) = if (-8_388_608..8_388_608).contains(&w) {
            if (-32_767..32_768).contains(&w) {
                if (-128..128).contains(&w) {
                    (1, o)
                } else {
                    (2, o + 1)
                }
            } else {
                (3, o + 2)
            }
        } else {
            (4, o + 3)
        };
        self.byte(op);
        for i in (0..width).rev() {
            self.byte(((w >> (8 * i)) & 0xff) as u8);
        }
    }

    /// `prune_movements` (tex.web:12239): a movement made inside a box cannot
    /// be reused outside it, because the pop restores the reader's w, x, y
    /// and z as well as its position.
    fn prune_movements(&mut self, at: usize) {
        while self.down.last().is_some_and(|m| m.location >= at) {
            self.down.pop();
        }
        while self.right.last().is_some_and(|m| m.location >= at) {
            self.right.pop();
        }
    }

    /// `dvi_pop` (tex.web:11970): a push with nothing between it and its pop
    /// is not written at all.
    fn dvi_pop(&mut self, at: usize) {
        if at == self.out.len() && self.ptr > 0 {
            self.out.pop();
            self.ptr -= 1;
        } else {
            self.byte(POP);
        }
    }

    // ------------------------------------------------------------ output

    /// A whatsit: an `xxx` opcode, as narrow as the length allows
    /// (tex.web:11990).  Nothing is drawn, so the cursor stays where it was,
    /// but `special_out` first brings the written position up to the
    /// reference point (`synch_h; synch_v`, tex.web:24819): the whatsit is
    /// emitted *after* the glue that precedes it, which is what makes a
    /// colour special start at the right place.  An empty special is still
    /// written, as `xxx1 0`.
    fn special(&mut self, bytes: &[u8]) {
        if bytes.starts_with(IMAGE_PREFIX) {
            // Images have no DVI opcode; XDV carries them as the driver's
            // `pdf:image` special, which xdvipdfmx turns into an XObject.
            if self.format == DviFormat::Xdv {
                if let Some(text) = internal_image_text(bytes) {
                    self.write_special(&text);
                }
            }
            return;
        }
        self.write_special(bytes);
    }

    fn write_special(&mut self, bytes: &[u8]) {
        self.synch_h();
        self.synch_v();
        let n = bytes.len();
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
        self.bytes(bytes);
    }

    /// Set one character and advance the reference point by its width: the
    /// viewer does the same, so the next movement has to be measured from
    /// where the character left it (tex.web:11840).
    ///
    /// XDV sets glyphs, not characters: 'set_glyphs w[4] k[2] xy[8k] g[2k]'
    /// (xetex.web:13897) carries a 16-bit glyph id that 'set1' cannot.  A run
    /// of one glyph is what a 'Glyph' node is; XeTeX writes the same command
    /// for a 'glyph_node' (xetex.web:30245-30253).
    fn character(&mut self, ch: u32, width: Scaled, native: bool) {
        if native {
            self.byte(SET_GLYPHS);
            self.four(width);
            self.two_unsigned(1);
            self.four(0); // x-offset, a 16.16 fixed point
            self.four(0); // y-offset
            self.bytes(&((ch as u16).to_be_bytes()));
        } else if ch < 128 {
            self.byte(ch as u8);
        } else {
            self.byte(SET1);
            self.byte((ch & 0xff) as u8);
        }
        self.cur_h = self.cur_h.saturating_add(width);
    }

    /// A shaped run: 'set_text_and_glyphs' (xetex.web:13899), the Unicode
    /// text then the positioned glyphs.
    ///
    /// The positions are absolute from the start of the run, in 16.16 points,
    /// and y is negative upwards.  A DVI-family
    /// reader that only knows 'set_glyphs' still draws the run; the text is
    /// what lets a converter keep the document's characters.
    fn native_word(&mut self, word: &prelum_box::Word) {
        self.byte(SET_TEXT_AND_GLYPHS);
        let mut units: Vec<u16> = Vec::with_capacity(word.chars.len());
        for &code in &word.chars {
            let character = char::from_u32(code).unwrap_or('\u{FFFD}');
            let mut pair = [0u16; 2];
            units.extend_from_slice(character.encode_utf16(&mut pair));
        }
        let text = units.len().min(usize::from(u16::MAX));
        self.two_unsigned(text as u16);
        for unit in &units[..text] {
            self.two_unsigned(*unit);
        }
        self.four(word.dims.width);
        let count = word.glyphs.len().min(usize::from(u16::MAX));
        self.two_unsigned(count as u16);
        let mut pen: i64 = 0;
        for glyph in &word.glyphs[..count] {
            let x = prelum_box::clamp(pen.saturating_add(i64::from(glyph.x_offset)));
            let y = prelum_box::clamp(-i64::from(glyph.y_offset));
            self.four(x);
            self.four(y);
            pen = pen.saturating_add(i64::from(glyph.advance));
        }
        for glyph in &word.glyphs[..count] {
            self.bytes(&glyph.glyph.to_be_bytes());
        }
    }

    fn select(&mut self, font: u16) {
        let n = self.number(font);
        if self.current == Some(n) {
            return;
        }
        if n < 64 {
            self.byte(FNT_NUM_0 + n as u8);
        } else {
            let width = operand_width(n);
            self.byte(FNT1 + width - 1);
            self.write_operand(n, width);
        }
        self.current = Some(n);
    }

    /// The DVI font number of a font, defining it the first time it is used.
    ///
    /// The number grows with the number of distinct fonts, not with the font
    /// id, so a document with more than 256 fonts gets numbers past 255.  Both
    /// formats can carry them: DVI has fnt2..fnt4 and fnt_def2..fnt_def4
    /// (tex.web:11848-11855), XDV has four bytes in 'define_native_font'.
    fn number(&mut self, font: u16) -> u32 {
        let at = usize::from(font);
        if self.numbers.len() <= at {
            self.numbers.resize(at + 1, None);
        }
        if let Some(n) = self.numbers[at] {
            return n;
        }
        let n = u32::try_from(self.numbers.iter().flatten().count()).unwrap_or(0);
        self.numbers[at] = Some(n);
        self.define(font);
        n
    }

    /// The definition of a font this file has numbered, if it has metrics.
    ///
    /// DVI writes fnt_def1..4.  XDV writes 'define_native_font'
    /// (xetex.web:13890): k[4] font number, s[4] size, flags[2], l[1] name,
    /// n[l] name, i[4] face index.  The size is Fixed, in points times
    /// 65536, which is the same number as DVI's scaled-point size, so
    /// 'def.scale' is written unchanged (XeTeX_ext.c:1630, 2318).
    fn define(&mut self, font: u16) {
        let n = match self.numbers.get(usize::from(font)).copied().flatten() {
            Some(n) => n,
            None => return,
        };
        let Some(def) = self.fonts.def(font) else {
            return;
        };
        let native = self.format == DviFormat::Xdv && self.fonts.native_font(font);
        if native {
            self.byte(DEFINE_NATIVE_FONT);
            self.four(n as i32);
            self.four(def.scale);
            // No vertical, colour, extend, slant or embolden: a prelum
            // glyph is a plain glyph of the font at its stated size.
            self.two_unsigned(0);
            let length = def.name.len().min(255);
            self.byte(length as u8);
            self.bytes(&def.name[..length]);
            // Face zero of the file; a collection would need an index.
            self.four(0);
        } else {
            let width = operand_width(n);
            self.byte(FNT_DEF1 + width - 1);
            self.write_operand(n, width);
            self.four(def.checksum as i32);
            self.four(def.scale);
            self.four(def.design);
            self.byte(u8::try_from(def.area.len()).unwrap_or(0));
            self.byte(u8::try_from(def.name.len()).unwrap_or(0));
            self.bytes(&def.area);
            self.bytes(&def.name);
        }
    }

    // ------------------------------------------------------------ bytes

    fn byte(&mut self, b: u8) {
        self.out.push(b);
        self.ptr += 1;
        if self.ptr == self.limit {
            // `dvi_swap` (tex.web:11934): the buffer goes out a half at a
            // time, so a movement in an earlier half can no longer change.
            if self.limit == DVI_BUF_SIZE {
                self.limit = HALF_BUF;
                self.ptr = 0;
            } else {
                self.limit = DVI_BUF_SIZE;
            }
            self.gone += HALF_BUF as usize;
        }
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
    }

    fn four(&mut self, v: i32) {
        self.bytes(&v.to_be_bytes());
    }

    fn two(&mut self, v: i32) {
        self.bytes(&(v as i16).to_be_bytes());
    }

    fn two_unsigned(&mut self, v: u16) {
        self.bytes(&v.to_be_bytes());
    }

    /// The narrowest byte count that holds a font number, in the order the
    /// font opcodes use (tex.web:11848).
    fn write_operand(&mut self, n: u32, width: u8) {
        for i in (0..width).rev() {
            self.byte(((n >> (8 * u32::from(i))) & 0xff) as u8);
        }
    }
}

/// The narrowest operand width for a font number: one byte below 256, then
/// two, three, four (tex.web:11848-11855; xetex.web:13863-13875).
fn operand_width(n: u32) -> u8 {
    if n < 0x100 {
        1
    } else if n < 0x1_0000 {
        2
    } else if n < 0x100_0000 {
        3
    } else {
        4
    }
}

/// The list and dimensions of a leader pattern that is a box.
fn leader_box(leader: &Node) -> Option<(&[Node], Dimensions, Scaled, GlueSetting, bool)> {
    match leader {
        Node::HList(b) => Some((&b.list, b.dims, b.shift, b.setting, false)),
        Node::VList(b) => Some((&b.list, b.dims, b.shift, b.setting, true)),
        _ => None,
    }
}



const IMAGE_PREFIX: &[u8] = b"\0prelum-image\0";

fn read_u32_le(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let slice = bytes.get(*at..*at + 4)?;
    *at += 4;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], at: &mut usize) -> Option<i32> {
    Some(read_u32_le(bytes, at)? as i32)
}

fn scaled_pt(sp: i32) -> String {
    let value = f64::from(sp) / 65_536.0;
    let mut text = format!("{value:.4}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

/// The `pdf:image` special xdvipdfmx reads for one internal image whatsit.
fn internal_image_text(bytes: &[u8]) -> Option<Vec<u8>> {
    let rest = bytes.strip_prefix(IMAGE_PREFIX)?;
    let (&_tag, body) = rest.split_first()?;
    let mut at = 0;
    let width = read_i32_le(body, &mut at)?;
    let height = read_i32_le(body, &mut at)?;
    let depth = read_i32_le(body, &mut at)?;
    let page = read_i32_le(body, &mut at)?;
    let path_len = usize::try_from(read_u32_le(body, &mut at)?).ok()?;
    let path_end = at.checked_add(path_len)?;
    let path = body.get(at..path_end)?;
    let path = String::from_utf8_lossy(path);
    let height = height.saturating_add(depth);
    Some(
        format!(
            "pdf:image width {}pt height {}pt page {} ({})",
            scaled_pt(width),
            scaled_pt(height),
            page.max(1),
            path
        )
        .into_bytes(),
    )
}
