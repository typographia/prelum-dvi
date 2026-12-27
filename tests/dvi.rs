//! DVI: what the writer puts in the file.
//!
//! Test names follow the obligations in spec/dvi.allium.  The tests read the
//! bytes back through a small decoder rather than comparing hex, so that a
//! failure names the opcode that was wrong.

use prelum_box::{
    Dimensions, Glue, HList, LeaderKind, Node, ShapedGlyph, Target, VList, MAX_DIMEN, NULL_DIMEN,
};
use prelum_dvi::{
    write, write_as, write_as_with_parameters, write_as_with_problems, DviFormat,
    DviParameters, FontDef, FontTable,
};

/// The fonts the tests use: cmr10 as id 0 and cmtt10 as id 1.
struct Fonts;

impl FontTable for Fonts {
    fn native_font(&self, _font: u16) -> bool {
        true
    }

    fn def(&self, font: u16) -> Option<FontDef> {
        let name: &[u8] = match font {
            0 => b"cmr10",
            1 => b"cmtt10",
            _ => return None,
        };
        Some(FontDef {
            name: name.to_vec(),
            area: Vec::new(),
            checksum: 0x4bf1_6079,
            scale: 655_360,
            design: 655_360,
            letterspace_shift: 0,
            letterspace_delta: 0,
        })
    }
}

/// The ten counters every bop records.
const COUNTS: [i32; 10] = [7, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn job(pages: Vec<VList>) -> Vec<u8> {
    job_as(DviFormat::Dvi, pages, &Fonts)
}

fn job_xdv(pages: Vec<VList>) -> Vec<u8> {
    job_as(DviFormat::Xdv, pages, &Fonts)
}

fn job_as(format: DviFormat, pages: Vec<VList>, fonts: &dyn FontTable) -> Vec<u8> {
    let pages: Vec<Node> = pages.into_iter().map(Node::VList).collect();
    let counts = vec![COUNTS; pages.len()];
    write_as(format, &pages, fonts, b"prelum test", &counts)
}

fn hbox(list: Vec<Node>, dims: Dimensions) -> Node {
    Node::HList(HList {
        list,
        dims,
        shift: 0,
        setting: Default::default(),
    })
}

fn natural_hbox(list: Vec<Node>) -> Node {
    let dims = HList::natural(&list);
    hbox(list, dims)
}

fn page(list: Vec<Node>) -> VList {
    VList::packed(list, Target::Natural, MAX_DIMEN)
}

fn glyph(font: u16, ch: u32, width: prelum_box::Scaled) -> Node {
    Node::glyph(font, ch, Dimensions::new(width, 0, 0))
}

// ---------------------------------------------------------------- decoding

#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    Pre {
        id: u8,
        comment: String,
    },
    Bop {
        counts: [i32; 10],
        previous: i32,
    },
    Eop,
    Set {
        ch: u32,
        wide: bool,
    },
    SetRule {
        height: i32,
        width: i32,
    },
    PutRule {
        height: i32,
        width: i32,
    },
    Push,
    Pop,
    Right {
        by: i32,
        bytes: usize,
        /// The register the command sets: `w` or `x`, with `bytes` zero for
        /// the parameterless `w0`/`x0` (tex.web:12091).
        register: Option<char>,
    },
    Down {
        by: i32,
        bytes: usize,
        /// The register the command sets: `y` or `z`.
        register: Option<char>,
    },
    FntNum(u32),
    FntDef {
        id: u32,
        name: String,
    },
    /// XDV's native font definition (xetex.web:13890).
    NativeFntDef {
        id: u32,
        size: i32,
        flags: u16,
        name: String,
        index: u32,
    },
    /// XDV's glyph run (xetex.web:13897): a width, then one x/y offset and
    /// a 16-bit glyph id per glyph.
    SetGlyphs {
        width: i32,
        glyphs: Vec<(i32, i32, u16)>,
    },
    /// XDV's shaped run (xetex.web:13899): the text in UTF-16 code units,
    /// then the same width/positions/glyph ids 'set_glyphs' carries.
    SetTextAndGlyphs {
        text: Vec<u16>,
        width: i32,
        glyphs: Vec<(i32, i32, u16)>,
    },
    Post {
        last_bop: i32,
        max_v: i32,
        max_h: i32,
        depth: i32,
        pages: i32,
    },
    PostPost {
        post: i32,
        id: u8,
    },
    Xxx {
        bytes: Vec<u8>,
    },
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    /// The spacing registers: right sets w and x, down sets y and z, and
    /// `w0`/`x0`/`y0`/`z0` repeat them (tex.web:12091).
    w: i32,
    x: i32,
    y: i32,
    z: i32,
    /// A push saves the four registers and a pop restores them, along with
    /// the position, which these tests do not track (dvitype.web:499).
    saved: Vec<(i32, i32, i32, i32)>,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader {
            bytes,
            at: 0,
            w: 0,
            x: 0,
            y: 0,
            z: 0,
            saved: Vec::new(),
        }
    }

    fn byte(&mut self) -> u8 {
        let byte = self.bytes[self.at];
        self.at += 1;
        byte
    }

    fn unsigned(&mut self, width: usize) -> i32 {
        let mut value: i64 = 0;
        for _ in 0..width {
            value = (value << 8) | i64::from(self.byte());
        }
        i32::try_from(value).expect("a DVI quantity fits in 32 bits")
    }

    fn signed(&mut self, width: usize) -> i32 {
        let mut value: i64 = 0;
        for _ in 0..width {
            value = (value << 8) | i64::from(self.byte());
        }
        let shift = 64 - 8 * i32::try_from(width).expect("a width");
        ((value << shift) >> shift) as i32
    }

    fn bytes(&mut self, length: usize) -> &'a [u8] {
        let out = &self.bytes[self.at..self.at + length];
        self.at += length;
        out
    }

    fn string(&mut self, length: usize) -> String {
        let bytes = &self.bytes[self.at..self.at + length];
        self.at += length;
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn op(&mut self) -> Option<(usize, Op)> {
        if self.at >= self.bytes.len() {
            return None;
        }
        let at = self.at;
        let code = self.byte();
        let op = match code {
            0..=127 => Op::Set {
                ch: u32::from(code),
                wide: false,
            },
            128..=131 => {
                let width = usize::from(code - 127);
                Op::Set {
                    ch: u32::try_from(self.unsigned(width)).expect("a character"),
                    wide: true,
                }
            }
            132 => Op::SetRule {
                height: self.signed(4),
                width: self.signed(4),
            },
            137 => Op::PutRule {
                height: self.signed(4),
                width: self.signed(4),
            },
            139 => {
                let mut counts = [0; 10];
                for count in &mut counts {
                    *count = self.signed(4);
                }
                Op::Bop {
                    counts,
                    previous: self.signed(4),
                }
            }
            140 => Op::Eop,
            141 => {
                self.saved.push((self.w, self.x, self.y, self.z));
                Op::Push
            }
            142 => {
                if let Some((w, x, y, z)) = self.saved.pop() {
                    self.w = w;
                    self.x = x;
                    self.y = y;
                    self.z = z;
                }
                Op::Pop
            }
            143..=146 => {
                // right1..right4 move by the operand but do not set w.
                let width = usize::from(code - 142);
                Op::Right {
                    by: self.signed(width),
                    bytes: width,
                    register: None,
                }
            }
            147..=151 => {
                // w0..w4: move by w; w1..w4 set it first.
                let width = usize::from(code - 147);
                if width > 0 {
                    self.w = self.signed(width);
                }
                Op::Right {
                    by: self.w,
                    bytes: width,
                    register: Some('w'),
                }
            }
            152..=156 => {
                // x0..x4.
                let width = usize::from(code - 152);
                if width > 0 {
                    self.x = self.signed(width);
                }
                Op::Right {
                    by: self.x,
                    bytes: width,
                    register: Some('x'),
                }
            }
            157..=160 => {
                // down1..down4 move by the operand but do not set y.
                let width = usize::from(code - 156);
                Op::Down {
                    by: self.signed(width),
                    bytes: width,
                    register: None,
                }
            }
            161..=165 => {
                // y0..y4.
                let width = usize::from(code - 161);
                if width > 0 {
                    self.y = self.signed(width);
                }
                Op::Down {
                    by: self.y,
                    bytes: width,
                    register: Some('y'),
                }
            }
            166..=170 => {
                // z0..z4.
                let width = usize::from(code - 166);
                if width > 0 {
                    self.z = self.signed(width);
                }
                Op::Down {
                    by: self.z,
                    bytes: width,
                    register: Some('z'),
                }
            }
            171..=234 => Op::FntNum(u32::from(code - 171)),
            235..=238 => {
                // fnt1..fnt4: the operand is one to four bytes (tex.web:11848).
                let width = usize::from(code - 234);
                Op::FntNum(u32::try_from(self.unsigned(width)).expect("a font number"))
            }
            239..=242 => {
                let width = usize::from(code - 238);
                let n = usize::try_from(self.unsigned(width)).expect("a special length");
                Op::Xxx {
                    bytes: self.bytes(n).to_vec(),
                }
            }
            243..=246 => {
                let width = usize::from(code - 242);
                let id = u32::try_from(self.unsigned(width)).expect("a font number");
                let _checksum = self.signed(4);
                let _scale = self.signed(4);
                let _design = self.signed(4);
                let area = usize::from(self.byte());
                let name = usize::from(self.byte());
                let _area = self.string(area);
                Op::FntDef {
                    id,
                    name: self.string(name),
                }
            }
            247 => {
                let id = self.byte();
                let _num = self.signed(4);
                let _den = self.signed(4);
                let _mag = self.signed(4);
                let length = usize::from(self.byte());
                Op::Pre {
                    id,
                    comment: self.string(length),
                }
            }
            248 => {
                let last_bop = self.signed(4);
                let _num = self.signed(4);
                let _den = self.signed(4);
                let _mag = self.signed(4);
                Op::Post {
                    last_bop,
                    max_v: self.signed(4),
                    max_h: self.signed(4),
                    depth: self.signed(2),
                    pages: self.signed(2),
                }
            }
            249 => {
                let post = self.signed(4);
                Op::PostPost {
                    post,
                    id: self.byte(),
                }
            }
            252 => {
                // define_native_font: k[4] s[4] flags[2] l[1] n[l] i[4]
                // (xetex.web:13890).  None of the optional trailing fields is
                // set in a prelum file.
                let id = u32::try_from(self.unsigned(4)).expect("a font number");
                let size = self.signed(4);
                let flags = u16::try_from(self.unsigned(2)).expect("flags");
                let length = usize::from(self.byte());
                let name = self.string(length);
                let index = u32::try_from(self.unsigned(4)).expect("a face index");
                Op::NativeFntDef {
                    id,
                    size,
                    flags,
                    name,
                    index,
                }
            }
            253 => {
                // set_glyphs: w[4] k[2] xy[8k] g[2k] (xetex.web:13897).
                let width = self.signed(4);
                let count = usize::try_from(self.unsigned(2)).expect("a glyph count");
                let mut xy = Vec::with_capacity(count);
                for _ in 0..count {
                    xy.push((self.signed(4), self.signed(4)));
                }
                let mut glyphs = Vec::with_capacity(count);
                for (x, y) in xy {
                    let glyph = u16::try_from(self.unsigned(2)).expect("a glyph id");
                    glyphs.push((x, y, glyph));
                }
                Op::SetGlyphs { width, glyphs }
            }
            254 => {
                // set_text_and_glyphs: l[2] t[2l] w[4] k[2] xy[8k] g[2k]
                // (xetex.web:13899).
                let length = usize::try_from(self.unsigned(2)).expect("a text length");
                let mut text = Vec::with_capacity(length);
                for _ in 0..length {
                    text.push(u16::try_from(self.unsigned(2)).expect("a UTF-16 unit"));
                }
                let width = self.signed(4);
                let count = usize::try_from(self.unsigned(2)).expect("a glyph count");
                let mut xy = Vec::with_capacity(count);
                for _ in 0..count {
                    xy.push((self.signed(4), self.signed(4)));
                }
                let mut glyphs = Vec::with_capacity(count);
                for (x, y) in xy {
                    let glyph = u16::try_from(self.unsigned(2)).expect("a glyph id");
                    glyphs.push((x, y, glyph));
                }
                Op::SetTextAndGlyphs {
                    text,
                    width,
                    glyphs,
                }
            }
            other => panic!("unknown opcode {other} at byte {at}"),
        };
        Some((at, op))
    }
}

/// Every opcode of the file, with the byte it started at.
fn ops(bytes: &[u8]) -> Vec<(usize, Op)> {
    let mut reader = Reader::new(bytes);
    let mut out = Vec::new();
    while let Some(op) = reader.op() {
        let done = matches!(op.1, Op::PostPost { .. });
        out.push(op);
        // The signature bytes after post_post are not opcodes.
        if done {
            break;
        }
    }
    out
}

/// The opcodes without their offsets.
fn codes(bytes: &[u8]) -> Vec<Op> {
    ops(bytes).into_iter().map(|(_, op)| op).collect()
}

/// The opcodes with the offsets that depend on the file's length blanked,
/// so that a test can compare a whole file's shape.
fn shape(bytes: &[u8]) -> Vec<Op> {
    codes(bytes)
        .into_iter()
        .map(|op| match op {
            Op::Post {
                max_v,
                max_h,
                depth,
                pages,
                ..
            } => Op::Post {
                last_bop: 0,
                max_v,
                max_h,
                depth,
                pages,
            },
            Op::PostPost { id, .. } => Op::PostPost { post: 0, id },
            other => other,
        })
        .collect()
}

fn rights(bytes: &[u8]) -> Vec<(i32, usize)> {
    codes(bytes)
        .into_iter()
        .filter_map(|op| match op {
            // A w or x command is a movement too, with no operand when the
            // command is w0 or x0.
            Op::Right { by, bytes, .. } => Some((by, bytes)),
            _ => None,
        })
        .collect()
}

fn downs(bytes: &[u8]) -> Vec<i32> {
    codes(bytes)
        .into_iter()
        .filter_map(|op| match op {
            Op::Down { by, .. } => Some(by),
            _ => None,
        })
        .collect()
}

fn definitions(bytes: &[u8]) -> Vec<(usize, String)> {
    ops(bytes)
        .into_iter()
        .filter_map(|(at, op)| match op {
            Op::FntDef { name, .. } => Some((at, name)),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------ rules

#[test]
fn rule_success_the_preamble_records_the_units() {
    let bytes = job(Vec::new());
    assert_eq!(bytes[0], 247, "the file starts with pre");
    assert_eq!(bytes[1], 2, "the format id");
    let number =
        |at: usize| i32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    assert_eq!(number(2), 25_400_000, "the unit fraction's numerator");
    assert_eq!(number(6), 473_628_672, "the denominator");
    assert_eq!(number(10), 1000, "the magnification");
    assert_eq!(bytes[14], 11, "the comment's length");
    assert_eq!(&bytes[15..26], b"prelum test");
    assert_eq!(
        codes(&bytes)[0],
        Op::Pre {
            id: 2,
            comment: "prelum test".to_string()
        }
    );
}

#[test]
fn rule_success_parameters_set_mag_and_page_offsets() {
    let pages = vec![Node::VList(page(vec![Node::rule(655_360, 327_680, 0)]))];
    let counts = vec![COUNTS];
    let parameters = DviParameters {
        mag: 2000,
        h_offset: 196_608,
        v_offset: -131_072,
    };
    let bytes = write_as_with_parameters(
        DviFormat::Dvi,
        &pages,
        &Fonts,
        b"prelum test",
        &counts,
        parameters,
    );
    let number = |at: usize| {
        i32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    };
    assert_eq!(number(10), 2000, "the preamble records the magnification");
    let post_at = ops(&bytes)
        .into_iter()
        .find_map(|(at, op)| matches!(op, Op::Post { .. }).then_some(at))
        .expect("a postamble");
    assert_eq!(number(post_at + 13), 2000, "the postamble repeats it");
    assert_eq!(rights(&bytes), vec![(196_608, 3)], "the page starts at hoffset");
    assert_eq!(downs(&bytes), vec![196_608], "the rule is placed at height+voffset");
    let post = ops(&bytes)
        .into_iter()
        .find_map(|(_, op)| match op {
            Op::Post {
                max_v,
                max_h,
                ..
            } => Some((max_v, max_h)),
            _ => None,
        })
        .expect("a postamble");
    assert_eq!(post, (196_608, 655_360 + 196_608));
}

#[test]
fn rule_success_a_page_starts_with_a_bop() {
    let bytes = job(vec![page(Vec::new())]);
    let codes = codes(&bytes);
    assert_eq!(
        codes[1],
        Op::Bop {
            counts: COUNTS,
            previous: -1,
        },
        "the first page points at no earlier page"
    );
    assert_eq!(codes[2], Op::Eop);
}

#[test]
fn rule_success_a_page_is_an_hbox_or_a_vbox() {
    // `ship_out` takes either kind and calls the matching list routine
    // (tex.web:12738): a rule on an hbox page is a `set_rule`, on a vbox page
    // a `put_rule`.  A writer that only accepted vboxes dropped
    // `\shipout\hbox{x}` without a word.
    let hbox_page = hbox(
        vec![Node::rule(1000, 100, 20)],
        Dimensions::new(1000, 120, 0),
    );
    let vbox_page = Node::VList(page(vec![Node::rule(1000, 100, 20)]));
    let counts = [COUNTS];
    let h = codes(&write(&[hbox_page], &Fonts, b"prelum test", &counts));
    let v = codes(&write(&[vbox_page], &Fonts, b"prelum test", &counts));
    assert!(
        h.iter().any(|op| matches!(op, Op::SetRule { .. })),
        "an hbox page sets its rules"
    );
    assert!(
        v.iter().any(|op| matches!(op, Op::PutRule { .. })),
        "a vbox page puts its rules"
    );
}

#[test]
fn rule_success_a_character_is_set_where_the_cursor_is() {
    let bytes = job(vec![page(vec![natural_hbox(vec![glyph(
        0,
        u32::from(b'A'),
        100,
    )])])]);
    assert_eq!(
        shape(&bytes),
        vec![
            Op::Pre {
                id: 2,
                comment: "prelum test".to_string()
            },
            Op::Bop {
                counts: COUNTS,
                previous: -1,
            },
            Op::Push,
            // The definition is written where the file first draws with the
            // font, inside the box that draws with it (tex.web:12383).
            Op::FntDef {
                id: 0,
                name: "cmr10".to_string()
            },
            Op::FntNum(0),
            Op::Set {
                ch: 65,
                wide: false
            },
            Op::Pop,
            Op::Eop,
            Op::Post {
                last_bop: 0,
                max_v: 0,
                max_h: 100,
                depth: 1,
                pages: 1,
            },
            Op::FntDef {
                id: 0,
                name: "cmr10".to_string()
            },
            Op::PostPost { post: 0, id: 2 },
        ]
    );
}

#[test]
fn rule_success_a_code_above_127_is_a_set1() {
    let bytes = job(vec![page(vec![natural_hbox(vec![glyph(0, 200, 100)])])]);
    assert!(
        codes(&bytes).contains(&Op::Set {
            ch: 200,
            wide: true
        }),
        "a code above 127 needs set1"
    );
    assert!(
        bytes.windows(2).any(|pair| pair == [128, 200]),
        "set1 takes one byte"
    );
}

#[test]
fn rule_success_a_kern_and_a_glue_advance_the_cursor() {
    let kern = natural_hbox(vec![glyph(0, 65, 100), Node::kern(1000), glyph(0, 66, 100)]);
    assert_eq!(rights(&job(vec![page(vec![kern])])), vec![(1000, 2)]);

    let glue = natural_hbox(vec![
        glyph(0, 65, 100),
        Node::glue(Glue::new(1000, 0, 0)),
        glyph(0, 66, 100),
    ]);
    assert_eq!(rights(&job(vec![page(vec![glue])])), vec![(1000, 2)]);
}

#[test]
fn rule_success_a_movement_is_relative() {
    // Two rules one above the other: the second moves down by one rule, not
    // by two, because the cursor is already at the bottom of the first.
    let first = Node::rule(100, 10, 0);
    let second = Node::rule(100, 10, 0);
    let bytes = job(vec![page(vec![first, second])]);
    assert_eq!(downs(&bytes), vec![10, 10]);
}

#[test]
fn rule_success_the_movement_is_as_narrow_as_it_fits() {
    let list = vec![
        glyph(0, 65, 0),
        Node::kern(10),
        glyph(0, 66, 0),
        Node::kern(1000),
        glyph(0, 67, 0),
        Node::kern(100_000),
        glyph(0, 68, 0),
        Node::kern(20_000_000),
        glyph(0, 69, 0),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    assert_eq!(
        rights(&bytes),
        vec![(10, 1), (1000, 2), (100_000, 3), (20_000_000, 4)]
    );

    // The boundary is `abs(w)`, the way TeX tests it (tex.web:12161):
    // -32768 needs three bytes and -32767 two, and -128 one while -129 two.
    let list = vec![
        glyph(0, 65, 0),
        Node::kern(-128),
        glyph(0, 66, 0),
        Node::kern(-129),
        glyph(0, 67, 0),
        Node::kern(32_767),
        glyph(0, 68, 0),
        Node::kern(-32_768),
        glyph(0, 69, 0),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    assert_eq!(
        rights(&bytes),
        vec![(-128, 1), (-129, 2), (32_767, 2), (-32_768, 3)]
    );
}

#[test]
fn rule_success_a_pop_restores_the_reference_point() {
    // The inner box moves the cursor down and back; the outer pop has to put
    // it back on the baseline, so the rule that follows moves by ten.
    let inner = Node::VList(VList::packed(
        vec![Node::rule(100, 10, 0)],
        Target::Natural,
        MAX_DIMEN,
    ));
    let outer = hbox(vec![inner], Dimensions::new(100, 10, 0));
    let rule = Node::rule(100, 10, 0);
    let bytes = job(vec![page(vec![outer, rule])]);
    let codes = codes(&bytes);
    let last_pop = codes
        .iter()
        .rposition(|op| *op == Op::Pop)
        .expect("the boxes are popped");
    let moved = match codes.get(last_pop + 1) {
        Some(Op::Down { by, .. }) => *by,
        other => panic!("no movement after the pop: {other:?}"),
    };
    assert_eq!(moved, 10, "the cursor is back on the page's first baseline");
}

#[test]
fn rule_success_a_repeated_movement_is_reused() {
    // The same width twice: the first command is rewritten to w2 and the
    // second is the parameterless w0 that repeats it (tex.web:12131).
    let list = vec![
        glyph(0, 65, 1000),
        Node::kern(1000),
        glyph(0, 66, 1000),
        Node::kern(1000),
        glyph(0, 67, 1000),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    assert_eq!(rights(&bytes), vec![(1000, 2), (1000, 0)]);
    assert!(
        codes(&bytes).iter().any(|op| matches!(
            op,
            Op::Right {
                register: Some('w'),
                by: 1000,
                bytes: 0
            }
        )),
        "the second movement reuses the first"
    );
}

#[test]
fn rule_failure_a_repeated_movement_is_reused_1() {
    // Different widths are different commands: nothing is reused, and each
    // movement carries its own operand.
    let list = vec![
        glyph(0, 65, 1000),
        Node::kern(1000),
        glyph(0, 66, 1000),
        Node::kern(2000),
        glyph(0, 67, 1000),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    assert_eq!(rights(&bytes), vec![(1000, 2), (2000, 2)]);
}

#[test]
fn rule_success_an_empty_box_leaves_no_push() {
    // A box that draws nothing would be a push immediately followed by its
    // pop, and TeX cancels the pair (tex.web:11970).
    let empty = hbox(Vec::new(), Dimensions::new(0, 0, 0));
    let bytes = job(vec![page(vec![hbox(
        vec![empty],
        Dimensions::new(0, 0, 0),
    )])]);
    let ops = codes(&bytes);
    assert!(!ops.contains(&Op::Push), "the push was cancelled");
    assert!(!ops.contains(&Op::Pop), "the pop was cancelled");
}

#[test]
fn rule_failure_an_empty_box_leaves_no_push_1() {
    // A box that draws something is pushed, so its pop has a position to
    // restore.
    let bytes = job(vec![page(vec![natural_hbox(vec![glyph(0, 65, 100)])])]);
    let ops = codes(&bytes);
    assert!(ops.contains(&Op::Push));
    assert!(ops.contains(&Op::Pop));
}

#[test]
fn rule_success_a_vertical_rule_is_a_put_rule() {
    // put_rule leaves the reference point alone, which a vlist rule needs:
    // the cursor has already moved past its bottom (tex.web:12602).
    let bytes = job(vec![page(vec![Node::rule(100, 10, 0)])]);
    let ops = codes(&bytes);
    assert!(ops.contains(&Op::PutRule {
        height: 10,
        width: 100
    }));
    assert!(!ops.contains(&Op::SetRule {
        height: 10,
        width: 100
    }));
    assert_eq!(downs(&bytes), vec![10], "the rule is drawn where it ends");
}

#[test]
fn rule_success_the_postamble_records_the_depth() {
    let one = job(vec![page(vec![natural_hbox(vec![glyph(0, 65, 100)])])]);
    let depth = |bytes: &[u8]| match codes(bytes)
        .into_iter()
        .find(|op| matches!(op, Op::Post { .. }))
    {
        Some(Op::Post { depth, .. }) => depth,
        _ => panic!("a postamble"),
    };
    assert_eq!(depth(&one), 1);

    let inner = natural_hbox(vec![glyph(0, 65, 100)]);
    let nested = job(vec![page(vec![natural_hbox(vec![inner])])]);
    assert_eq!(depth(&nested), 2);
}

#[test]
fn rule_success_a_rule_is_a_set_rule() {
    let rule = Node::rule(NULL_DIMEN, NULL_DIMEN, NULL_DIMEN);
    let box_dims = Dimensions::new(1000, 100, 20);
    let bytes = job(vec![page(vec![hbox(vec![rule], box_dims)])]);
    assert!(
        codes(&bytes).contains(&Op::SetRule {
            height: 120,
            width: 1000
        }),
        "the rule is the size of its box"
    );
}

#[test]
fn rule_success_an_empty_rule_is_not_drawn() {
    let nothing = job(vec![page(vec![hbox(
        vec![Node::rule(0, 100, 0)],
        Dimensions::new(1000, 100, 20),
    )])]);
    assert!(
        !codes(&nothing)
            .iter()
            .any(|op| matches!(op, Op::SetRule { .. })),
        "a rule with no width draws nothing"
    );
}

// ---------------------------------------------------------------- leaders

/// The right movements a list makes, in order.
fn right_steps(ops: &[Op]) -> Vec<i32> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Right { by, .. } => Some(*by),
            _ => None,
        })
        .collect()
}

/// One leader node in a page of its own, with a box of `width` filling
/// `room`.
fn leader_page(kind: LeaderKind, width: i32, room: i32) -> Vec<u8> {
    let pattern = natural_hbox(vec![Node::rule(width, 100, 0)]);
    let leaders = Node::leaders(kind, Glue::new(room, 0, 0), pattern);
    job(vec![page(vec![natural_hbox(vec![leaders])])])
}

#[test]
fn rule_success_a_leaders_start_at_the_start() {
    // 10pt of room, a 3pt pattern: three copies at 0, 3pt and 6pt, and the
    // 1pt that does not fit stays at the end.  The second movement repeats
    // the first with w0.
    let ops = codes(&leader_page(LeaderKind::Normal, 3 * 65_536, 10 * 65_536));
    let drawn = ops
        .iter()
        .filter(|op| matches!(op, Op::SetRule { .. }))
        .count();
    assert_eq!(drawn, 3, "three whole copies fit");
    assert_eq!(right_steps(&ops), vec![3 * 65_536, 3 * 65_536]);
}

#[test]
fn rule_success_a_leader_run_ends_where_its_glue_ends() {
    // The leaders branch jumps to `next_p`, so the glue is not added to the
    // cursor a second time (tex.web:12477).  Three 3pt copies fill 9pt of the
    // 10pt glue; TeX restores `dvi_h` after each copy, so the step to the
    // rule is 4pt and not 1pt, but the rule still lands at 10pt.  A writer
    // that adds the width again makes the steps sum to 19pt.
    let pattern = natural_hbox(vec![Node::rule(3 * 65_536, 100, 0)]);
    let leaders = Node::leaders(LeaderKind::Normal, Glue::new(10 * 65_536, 0, 0), pattern);
    let after = Node::rule(65_536, 100, 0);
    let ops = codes(&job(vec![page(vec![natural_hbox(vec![leaders, after])])]));
    let steps = right_steps(&ops);
    assert_eq!(steps, vec![3 * 65_536, 3 * 65_536, 4 * 65_536]);
    assert_eq!(steps.iter().sum::<i32>(), 10 * 65_536);
}

#[test]
fn rule_success_a_cleaders_splits_the_leftover() {
    // TeX adds ten units to the room before it divides (tex.web:12470), so
    // the leftover is 65546 rather than 65536 and the first copy starts
    // 32773 units in.
    let ops = codes(&leader_page(LeaderKind::Centered, 3 * 65_536, 10 * 65_536));
    assert_eq!(right_steps(&ops), vec![32_773, 3 * 65_536, 3 * 65_536]);
}

#[test]
fn rule_success_an_xleaders_spreads_the_leftover() {
    // Three copies over 10pt: the 65546 units that do not fit become
    // 16386 between each pair, with half of what is left over at each end.
    let ops = codes(&leader_page(LeaderKind::Expanded, 3 * 65_536, 10 * 65_536));
    assert_eq!(right_steps(&ops), vec![16_387, 212_994, 212_994]);
}

#[test]
fn rule_success_a_pattern_with_no_size_draws_nothing() {
    let ops = codes(&leader_page(LeaderKind::Normal, 0, 10 * 65_536));
    assert!(
        !ops.iter().any(|op| matches!(op, Op::SetRule { .. })),
        "a pattern with no width would repeat forever"
    );
}

#[test]
fn rule_success_a_rule_pattern_fills_the_glue() {
    // A rule is not repeated: TeX draws one rule whose width is the glue's
    // and whose height and depth are the pattern's (tex.web:12464).
    let pattern = Node::rule(3 * 65_536, 100, 20);
    let leaders = Node::leaders(LeaderKind::Normal, Glue::new(10 * 65_536, 0, 0), pattern);
    let ops = codes(&job(vec![page(vec![natural_hbox(vec![leaders])])]));
    let rules: Vec<(i32, i32)> = ops
        .iter()
        .filter_map(|op| match op {
            Op::SetRule { height, width } => Some((*height, *width)),
            _ => None,
        })
        .collect();
    assert_eq!(rules, vec![(120, 10 * 65_536)]);
}

#[test]
fn rule_success_a_rule_leader_in_a_vlist_covers_the_glue() {
    // `fin_rule` adds the glue to `cur_v` before it puts the rule, and a
    // `put_rule` grows upward from the current point, so the rule covers the
    // glue (tex.web:12601).  A writer that puts the rule where the cursor
    // stands draws it one glue too high.
    let pattern = Node::rule(NULL_DIMEN, 2 * 65_536, 0);
    let leaders = Node::leaders(LeaderKind::Normal, Glue::new(10 * 65_536, 0, 0), pattern);
    let vbox = VList {
        list: vec![leaders],
        dims: Dimensions::new(100 * 65_536, 10 * 65_536, 0),
        shift: 0,
        setting: Default::default(),
    };
    let ops = codes(&job(vec![vbox]));
    let at = ops
        .iter()
        .position(|op| matches!(op, Op::PutRule { .. }))
        .expect("a rule pattern is put once");
    assert_eq!(
        ops[at],
        Op::PutRule {
            height: 10 * 65_536,
            width: 100 * 65_536,
        }
    );
    assert!(
        matches!(ops[at - 1], Op::Down { by, .. } if by == 10 * 65_536),
        "the rule is put at the end of the glue: {:?}",
        ops[at - 1]
    );
}

#[test]
fn rule_failure_a_vertical_rule_is_a_put_rule_1() {
    // In an hlist the rule is a set_rule, which moves the reference point
    // past it.
    let bytes = job(vec![page(vec![hbox(
        vec![Node::rule(100, 10, 0)],
        Dimensions::new(100, 10, 0),
    )])]);
    let ops = codes(&bytes);
    assert!(ops.contains(&Op::SetRule {
        height: 10,
        width: 100
    }));
    assert!(!ops.contains(&Op::PutRule {
        height: 10,
        width: 100
    }));
}

#[test]
fn rule_failure_a_rule_pattern_fills_the_glue_1() {
    // A box pattern is repeated as many times as it fits, which is what the
    // rule case does not do.
    let ops = codes(&leader_page(LeaderKind::Normal, 3 * 65_536, 10 * 65_536));
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(op, Op::SetRule { .. }))
            .count(),
        3
    );
}

#[test]
fn rule_success_a_special_becomes_an_xxx_opcode() {
    // The whatsit sits between two rules and draws nothing: the cursor does
    // not move, and the bytes are the ones \special was given.
    let list = vec![
        Node::rule(100, 100, 0),
        Node::special(b"hello".to_vec()),
        Node::rule(100, 100, 0),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let ops = codes(&bytes);
    assert!(
        ops.contains(&Op::Xxx {
            bytes: b"hello".to_vec()
        }),
        "the special is an xxx opcode"
    );
    // Two rules, and no movement between them: set_rule advances both the
    // reader's reference point and TeX's cursor, so the whatsit's neighbours
    // are already where they belong.
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(op, Op::SetRule { .. }))
            .count(),
        2
    );
    assert_eq!(right_steps(&ops), Vec::<i32>::new());
}

#[test]
fn rule_success_a_special_is_written_where_the_glue_before_it_ends() {
    // `special_out` synchronises first (`synch_h; synch_v`, tex.web:24819),
    // so a whatsit that follows a space is written at the position *after*
    // the space.  Without it the special lands where the previous character
    // ended, and dvips starts the colour one space too early.
    let list = vec![
        glyph(0, 65, 100),
        Node::glue(Glue::new(200, 0, 0)),
        Node::special(b"hi".to_vec()),
        glyph(0, 66, 100),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let ops = codes(&bytes);
    let special = ops
        .iter()
        .position(|op| matches!(op, Op::Xxx { .. }))
        .expect("an xxx opcode");
    assert_eq!(right_steps(&ops[..special]), vec![200]);
    // The whatsit itself moves nothing.
    assert!(right_steps(&ops[special..]).is_empty());
}

#[test]
fn rule_failure_a_special_is_written_where_the_glue_before_it_ends_1() {
    // With no glue before it the special is already where the cursor is, so
    // synchronising writes no movement.
    let list = vec![
        glyph(0, 65, 100),
        Node::special(b"hi".to_vec()),
        glyph(0, 66, 100),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let ops = codes(&bytes);
    let special = ops
        .iter()
        .position(|op| matches!(op, Op::Xxx { .. }))
        .expect("an xxx opcode");
    assert!(right_steps(&ops[..special]).is_empty());
}

#[test]
fn rule_success_the_font_is_defined_once() {
    let list = vec![glyph(0, 65, 100), glyph(0, 66, 100)];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let defined = definitions(&bytes);
    assert_eq!(
        defined.len(),
        2,
        "once in the page and once in the postamble"
    );
    assert_eq!(defined[0].1, "cmr10");
    assert_eq!(defined[1].1, "cmr10");
}

#[test]
fn rule_success_a_font_is_defined_before_it_is_selected() {
    let list = vec![glyph(1, 65, 100), glyph(0, 66, 100)];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let codes = codes(&bytes);
    let define = codes
        .iter()
        .position(|op| matches!(op, Op::FntDef { id: 0, .. }))
        .expect("a definition");
    let select = codes
        .iter()
        .position(|op| *op == Op::FntNum(0))
        .expect("a selection");
    assert!(define < select, "the definition comes before the selection");
    let first = codes
        .iter()
        .position(|op| matches!(op, Op::FntDef { .. }))
        .expect("a definition");
    assert_eq!(
        codes[first],
        Op::FntDef {
            id: 0,
            name: "cmtt10".to_string()
        },
        "fonts are numbered in order of first use"
    );
}

#[test]
fn rule_success_the_postamble_names_the_last_page() {
    let bytes = job(vec![page(Vec::new()), page(Vec::new())]);
    let ops = ops(&bytes);
    let last_bop = ops
        .iter()
        .rev()
        .find(|(_, op)| matches!(op, Op::Bop { .. }))
        .map(|(at, _)| *at)
        .expect("a bop");
    let (post_at, post) = ops
        .iter()
        .find(|(_, op)| matches!(op, Op::Post { .. }))
        .expect("a postamble");
    match post {
        Op::Post {
            last_bop: at,
            pages,
            ..
        } => {
            assert_eq!(*at, i32::try_from(last_bop).expect("an offset"));
            assert_eq!(*pages, 2);
        }
        _ => unreachable!(),
    }
    let post_post = ops
        .iter()
        .find(|(_, op)| matches!(op, Op::PostPost { .. }))
        .expect("a post_post");
    match post_post.1 {
        Op::PostPost { post: at, .. } => {
            assert_eq!(at, i32::try_from(*post_at).expect("an offset"));
        }
        _ => unreachable!(),
    }
}

#[test]
fn rule_success_the_postamble_lists_the_fonts() {
    let list = vec![glyph(0, 65, 100), glyph(1, 66, 100)];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let ops = ops(&bytes);
    let post = ops
        .iter()
        .position(|(_, op)| matches!(op, Op::Post { .. }))
        .expect("a postamble");
    let names: Vec<String> = ops[post..]
        .iter()
        .filter_map(|(_, op)| match op {
            Op::FntDef { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["cmr10".to_string(), "cmtt10".to_string()]);
}

#[test]
fn rule_success_the_file_ends_with_the_signature() {
    let bytes = job(vec![page(Vec::new())]);
    assert_eq!(&bytes[bytes.len() - 4..], &[223, 223, 223, 223]);
    for pages in [0, 1, 3] {
        let bytes = job((0..pages).map(|_| page(Vec::new())).collect());
        assert_eq!(bytes.len() % 4, 0, "a DVI file is a multiple of four bytes");
    }
}

#[test]
fn rule_success_a_discretionary_is_dropped() {
    let disc = Node::disc(Vec::new(), Vec::new(), vec![glyph(0, 45, 100)]);
    let bytes = job(vec![page(vec![natural_hbox(vec![disc])])]);
    assert!(
        !codes(&bytes).iter().any(|op| matches!(op, Op::Set { .. })),
        "a discretionary that survives to shipout prints nothing"
    );
}

#[test]
fn rule_success_a_math_boundary_moves_the_cursor() {
    // `kern_node,math_node: cur_h:=cur_h+width(p)` (tex.web:12401): the
    // boundary takes `\mathsurround`'s room before and after the formula,
    // so the glyph after it starts twelve points further right, and the
    // boundary itself writes nothing into the file.
    let bytes = job(vec![page(vec![natural_hbox(vec![
        glyph(0, u32::from(b'A'), 100),
        Node::Math(prelum_box::MathNode {
            before: true,
            width: 7,
        }),
        Node::Math(prelum_box::MathNode {
            before: false,
            width: 5,
        }),
        glyph(0, u32::from(b'B'), 100),
    ])])]);
    let movements: Vec<i32> = rights(&bytes).into_iter().map(|(by, _)| by).collect();
    assert_eq!(movements, vec![12], "nothing but the boundary's room");
    assert_eq!(
        codes(&bytes)
            .into_iter()
            .filter(|op| matches!(op, Op::Set { .. }))
            .count(),
        2
    );
}

#[test]
fn a_tag_changes_no_dvi_bytes() {
    // A host tag is a marker for the host's own list: it is not written.
    let build = |tagged: bool| {
        let mut list = vec![glyph(0, u32::from(b'a'), 5 * 65_536)];
        if tagged {
            list.push(Node::Tag(9));
        }
        list.push(glyph(0, u32::from(b'b'), 5 * 65_536));
        job(vec![page(vec![natural_hbox(list)])])
    };
    assert_eq!(build(true), build(false), "a tag is not output");
}
// ------------------------------------------------------------------- xdv

/// A font table that answers for any id below 300, so that a page can use
/// more fonts than one byte can number.
struct ManyFonts;

impl FontTable for ManyFonts {
    fn native_font(&self, _font: u16) -> bool {
        true
    }

    fn def(&self, font: u16) -> Option<FontDef> {
        (font < 300).then(|| FontDef {
            name: format!("f{font}").into_bytes(),
            area: Vec::new(),
            checksum: 0x4bf1_6079,
            scale: 655_360,
            design: 655_360,
            letterspace_shift: 0,
            letterspace_delta: 0,
        })
    }
}

#[test]
fn xdv_success_the_preamble_id_is_seven() {
    // XeTeX sets the format byte to 7 in both pre and post_post
    // (xetex.web:13964, 14614, 15313); TeX82's 2 would make a reader take
    // set_glyphs for something else.
    let bytes = job_xdv(Vec::new());
    assert_eq!(bytes[0], 247, "the file starts with pre");
    assert_eq!(bytes[1], 7, "the XDV format id");
    match ops(&bytes).last().map(|(_, op)| op) {
        Some(Op::PostPost { id, .. }) => assert_eq!(*id, 7, "post_post repeats the id"),
        other => panic!("no post_post: {other:?}"),
    }
}

#[test]
fn xdv_success_a_font_is_a_native_definition() {
    // define_native_font k[4] s[4] flags[2] l[1] n[l] i[4]
    // (xetex.web:13890).  The size is the DVI scaled-point size: both are
    // points times 65536.
    let bytes = job_xdv(vec![page(vec![natural_hbox(vec![glyph(0, 65, 100)])])]);
    assert!(
        codes(&bytes).contains(&Op::NativeFntDef {
            id: 0,
            size: 655_360,
            flags: 0,
            name: "cmr10".to_string(),
            index: 0,
        }),
        "the definition names the file, not a TFM: {:?}",
        codes(&bytes)
    );
    assert!(
        !codes(&bytes)
            .iter()
            .any(|op| matches!(op, Op::FntDef { .. })),
        "XDV draws with native fonts, so it writes no fnt_def"
    );
}

#[test]
fn xdv_success_a_glyph_id_is_sixteen_bits() {
    // A glyph id is 16 bits: set_glyphs writes g[2k] (xetex.web:13897).
    // DVI's set1 would truncate 0x1234 to 0x34.
    let bytes = job_xdv(vec![page(vec![natural_hbox(vec![glyph(0, 0x1234, 100)])])]);
    assert!(
        codes(&bytes).contains(&Op::SetGlyphs {
            width: 100,
            glyphs: vec![(0, 0, 0x1234)],
        }),
        "one glyph of id 0x1234: {:?}",
        codes(&bytes)
    );
    assert!(
        !codes(&bytes).iter().any(|op| matches!(op, Op::Set { .. })),
        "a native glyph is not a DVI character"
    );
}

#[test]
fn xdv_success_every_glyph_is_a_glyph_run() {
    // A glyph id below 128 is still a glyph id, not the DVI character 64; it
    // goes through set_glyphs like any other.
    let bytes = job_xdv(vec![page(vec![natural_hbox(vec![glyph(0, 65, 100)])])]);
    assert!(codes(&bytes).contains(&Op::SetGlyphs {
        width: 100,
        glyphs: vec![(0, 0, 65)],
    }));
}

#[test]
fn xdv_success_a_shaped_run_is_text_then_glyphs() {
    // set_text_and_glyphs: l[2] t[2l] w[4] k[2] xy[8k] g[2k]
    // (xetex.web:13899).  The glyph positions are absolute from the start of
    // the run, and y is negative upwards, so an upward offset of 3 is -3 in
    // the node and 3 in the file.
    let glyphs = vec![ShapedGlyph {
        glyph: 0x1234,
        advance: 100,
        x_offset: 5,
        y_offset: -3,
        cluster: 0,
    }];
    let word = Node::word(
        0,
        vec![u32::from('f'), u32::from('i')],
        glyphs,
        Dimensions::new(100, 70, 10),
        false,
    );
    let bytes = job_xdv(vec![page(vec![natural_hbox(vec![word])])]);
    assert!(
        codes(&bytes).contains(&Op::SetTextAndGlyphs {
            text: vec![u32::from('f') as u16, u32::from('i') as u16],
            width: 100,
            glyphs: vec![(5, 3, 0x1234)],
        }),
        "the text and the glyph run: {:?}",
        codes(&bytes)
    );
    assert!(
        !codes(&bytes)
            .iter()
            .any(|op| matches!(op, Op::SetGlyphs { .. })),
        "a shaped run is not a plain set_glyphs"
    );
}

#[test]
fn xdv_success_a_shaped_run_writes_utf16() {
    // A scalar above the BMP is two UTF-16 code units, which is what
    // 't[2l]' holds (xetex.web:13899).
    let glyphs = vec![ShapedGlyph {
        glyph: 27,
        advance: 50,
        ..ShapedGlyph::default()
    }];
    let word = Node::word(
        0,
        vec![0x1F600],
        glyphs,
        Dimensions::new(50, 0, 0),
        false,
    );
    let bytes = job_xdv(vec![page(vec![natural_hbox(vec![word])])]);
    assert!(
        codes(&bytes).contains(&Op::SetTextAndGlyphs {
            text: vec![0xD83D, 0xDE00],
            width: 50,
            glyphs: vec![(0, 0, 27)],
        }),
        "a surrogate pair: {:?}",
        codes(&bytes)
    );
}

#[test]
fn xdv_success_a_shaped_run_advances_the_cursor() {
    // A word takes its width, like a glyph branch does, so the next node is
    // placed after it.
    let first = Node::word(
        0,
        vec![u32::from('f')],
        vec![ShapedGlyph {
            glyph: 1,
            advance: 100,
            ..ShapedGlyph::default()
        }],
        Dimensions::new(100, 10, 0),
        false,
    );
    let second = Node::word(
        0,
        vec![u32::from('i')],
        vec![ShapedGlyph {
            glyph: 2,
            advance: 70,
            ..ShapedGlyph::default()
        }],
        Dimensions::new(70, 10, 0),
        false,
    );
    let bytes = job_xdv(vec![page(vec![natural_hbox(vec![
        first,
        Node::kern(50),
        second,
    ])])]);
    let max_h = codes(&bytes).into_iter().find_map(|op| match op {
        Op::Post { max_h, .. } => Some(max_h),
        _ => None,
    });
    assert_eq!(max_h, Some(220), "100 + 50 + 70");
}

/// The font numbers a page defines before its postamble, in order.
fn numbered(bytes: &[u8]) -> Vec<u32> {
    let post = ops(bytes)
        .into_iter()
        .position(|(_, op)| matches!(op, Op::Post { .. }))
        .expect("a postamble");
    ops(bytes)[..post]
        .iter()
        .filter_map(|(_, op)| match op {
            Op::FntDef { id, .. } | Op::NativeFntDef { id, .. } => Some(*id),
            _ => None,
        })
        .collect()
}

/// A page that uses fonts 0 through 299, one glyph each.
fn many_font_page() -> Vec<VList> {
    let list = (0..300).map(|font| glyph(font, 65, 0)).collect();
    vec![page(vec![natural_hbox(list)])]
}

#[test]
fn rule_success_a_font_number_above_255_is_not_a_collision() {
    // DVI has fnt2..fnt4 and fnt_def2..fnt_def4 (tex.web:11848-11855).  The
    // writer used to cast the number to u8, so the 257th font silently got
    // number 0; 300 fonts must number 0..299.
    let bytes = job_as(DviFormat::Dvi, many_font_page(), &ManyFonts);
    assert_eq!(numbered(&bytes), (0..300).collect::<Vec<u32>>());
    let ops = ops(&bytes);
    let (at, _) = ops
        .iter()
        .find(|(_, op)| *op == Op::FntNum(256))
        .expect("font 256 is selected");
    assert_eq!(bytes[*at], 236, "fnt2 carries a two-byte font number");
}

#[test]
fn xdv_success_a_font_number_above_255_is_not_a_collision() {
    let bytes = job_as(DviFormat::Xdv, many_font_page(), &ManyFonts);
    assert_eq!(numbered(&bytes), (0..300).collect::<Vec<u32>>());
    assert!(codes(&bytes)
        .iter()
        .any(|op| matches!(op, Op::NativeFntDef { id: 256, .. })));
}

#[test]
fn xdv_success_xdvipdfmx_accepts_the_file() {
    use std::process::Command;

    // The one end-to-end check: a real OpenType file, our XDV, and the
    // program that turns XDV into PDF.  If either is absent, there is
    // nothing to check; the byte tests above still hold.
    let otf = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../refs/engines/texlive-source/texk/dvisvgm/dvisvgm-src/tests/data/lmmono12-regular.otf");
    if !otf.is_file() || Command::new("xdvipdfmx").arg("-v").output().is_err() {
        return;
    }
    let otf = otf.canonicalize().expect("the font path");

    struct OneFont {
        name: Vec<u8>,
    }
    impl FontTable for OneFont {
        fn native_font(&self, _font: u16) -> bool {
            true
        }

        fn def(&self, _font: u16) -> Option<FontDef> {
            Some(FontDef {
                name: self.name.clone(),
                area: Vec::new(),
                checksum: 0,
                scale: 655_360,
                design: 655_360,
            letterspace_shift: 0,
            letterspace_delta: 0,
            })
        }
    }

    let pages = vec![page(vec![natural_hbox(vec![glyph(0, 65, 655_360)])])];
    let bytes = job_as(DviFormat::Xdv, pages, &OneFont {
        name: otf.to_string_lossy().into_owned().into_bytes(),
    });

    let dir = std::env::temp_dir().join(format!(
        "prelum-xdv-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    let xdv = dir.join("test.xdv");
    let pdf = dir.join("test.pdf");
    std::fs::write(&xdv, &bytes).expect("the XDV");
    let output = Command::new("xdvipdfmx")
        .arg("-q")
        .arg("-o")
        .arg(&pdf)
        .arg(&xdv)
        .output()
        .expect("xdvipdfmx");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let produced = std::fs::read(&pdf).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "xdvipdfmx rejected the file: {stderr}"
    );
    assert!(
        produced.starts_with(b"%PDF"),
        "xdvipdfmx wrote no PDF: {stderr}"
    );
}



#[test]
fn rule_success_a_right_to_left_run_reverses_in_dvi() {
    use prelum_box::DirKind;
    // The same 10pt rule, 5pt kern, 20pt rule as the scene test: the run is
    // 35pt wide, the first rule sits at 25 and the second at 0.  `set_rule`
    // advances the reader, so the movements are +250 to the first rule and
    // -350 back to the second.
    let list = vec![
        Node::Dir(DirKind::BeginR),
        Node::rule(100, 100, 0),
        Node::kern(50),
        Node::rule(200, 100, 0),
        Node::Dir(DirKind::EndR),
    ];
    let bytes = job(vec![page(vec![natural_hbox(list)])]);
    let ops = codes(&bytes);
    assert_eq!(right_steps(&ops), vec![250, -350]);
}

#[test]
fn rule_failure_unmatched_direction_directives_are_reported_by_dvi() {
    use prelum_box::DirKind;
    let pages = vec![Node::VList(page(vec![natural_hbox(vec![
        Node::Dir(DirKind::BeginL),
        Node::Dir(DirKind::EndL),
        Node::Dir(DirKind::EndL),
    ])]))];
    let counts = vec![COUNTS];
    let (_, problems) = write_as_with_problems(
        DviFormat::Dvi,
        &pages,
        &Fonts,
        b"prelum test",
        &counts,
    );
    assert_eq!((problems.missing, problems.extra), (0, 1));
    assert_eq!(
        problems.report().as_deref(),
        Some("\\endL or \\endR problem (0 missing, 1 extra)")
    );
}


/// A font table whose cmr10 is letterspaced: every 110sp box has a 10sp
/// extra width and the ink sits 5sp into it.
struct SpacedFonts;

impl FontTable for SpacedFonts {
    fn def(&self, font: u16) -> Option<FontDef> {
        (font == 0).then(|| FontDef {
            name: b"cmr10".to_vec(),
            area: Vec::new(),
            checksum: 0x4bf1_6079,
            scale: 655_360,
            design: 655_360,
            letterspace_shift: 5,
            letterspace_delta: 10,
        })
    }
}

#[test]
fn rule_success_a_letterspaced_font_shifts_and_re_advances_in_dvi() {
    // Two 110sp boxes with a 10sp letterspace delta: the first glyph is
    // moved 5sp right, and the second follows by the remaining 10sp after
    // the original 100sp advance a DVI reader computes from the base font.
    let pages: Vec<Node> = vec![Node::VList(page(vec![natural_hbox(vec![
        glyph(0, 65, 110),
        glyph(0, 66, 110),
    ])]))];
    let counts = vec![COUNTS];
    let bytes = write_as(DviFormat::Dvi, &pages, &SpacedFonts, b"prelum test", &counts);
    let ops = codes(&bytes);
    assert_eq!(right_steps(&ops), vec![5, 10]);
    assert_eq!(
        ops.iter().filter(|op| matches!(op, Op::Set { .. })).count(),
        2
    );
}


/// A TFM font table for XDV: ordinary fonts stay on DVI fnt_def/set_char.
struct TfmFonts;

impl FontTable for TfmFonts {
    fn def(&self, font: u16) -> Option<FontDef> {
        (font == 0).then(|| FontDef {
            name: b"cmr10".to_vec(),
            area: Vec::new(),
            checksum: 0x4bf1_6079,
            scale: 655_360,
            design: 655_360,
            letterspace_shift: 0,
            letterspace_delta: 0,
        })
    }
}

#[test]
fn xdv_success_a_tfm_font_uses_classic_defs_and_characters() {
    // XeTeX writes ordinary TFM fonts in XDV as fnt_def + set_char, not as
    // native fonts (which would make xdvipdfmx resolve glyph ids through
    // the wrong encoding).
    let bytes = job_as(
        DviFormat::Xdv,
        vec![page(vec![natural_hbox(vec![glyph(0, 72, 100)])])],
        &TfmFonts,
    );
    let decoded = codes(&bytes);
    assert!(decoded.iter().any(|op| matches!(op, Op::FntDef { id: 0, .. })));
    assert!(!decoded
        .iter()
        .any(|op| matches!(op, Op::NativeFntDef { .. })));
    assert!(decoded
        .iter()
        .any(|op| matches!(op, Op::Set { ch: 72, .. })));
    assert!(!decoded
        .iter()
        .any(|op| matches!(op, Op::SetGlyphs { .. })));
}

struct MixedFonts;

impl FontTable for MixedFonts {
    fn def(&self, font: u16) -> Option<FontDef> {
        let name: &[u8] = match font {
            0 => b"cmr10",
            1 => b"OpenType",
            _ => return None,
        };
        Some(FontDef {
            name: name.to_vec(),
            area: Vec::new(),
            checksum: 0x4bf1_6079,
            scale: 655_360,
            design: 655_360,
            letterspace_shift: 0,
            letterspace_delta: 0,
        })
    }

    fn native_font(&self, font: u16) -> bool {
        font == 1
    }
}

#[test]
fn xdv_success_mixes_classic_tfm_and_native_opentype_fonts() {
    let bytes = job_as(
        DviFormat::Xdv,
        vec![page(vec![natural_hbox(vec![
            glyph(0, 72, 100),
            glyph(1, 72, 100),
        ])])],
        &MixedFonts,
    );
    let decoded = codes(&bytes);
    assert!(decoded
        .iter()
        .any(|op| matches!(op, Op::FntDef { id: 0, name } if name == "cmr10")));
    assert!(decoded
        .iter()
        .any(|op| matches!(op, Op::NativeFntDef { id: 1, name, .. } if name == "OpenType")));
    assert!(decoded.iter().any(|op| matches!(op, Op::Set { ch: 72, .. })));
    assert!(decoded.iter().any(|op| matches!(
        op,
        Op::SetGlyphs { glyphs, .. } if glyphs == &[(0, 0, 72)]
    )));
}

#[test]
fn xdv_success_letterspaced_tfm_stays_classic() {
    // Letterspacing must not turn a TFM font into an XDV native font: the
    // glyphs remain classic `set_char`s with the shift/delta movements.
    let pages: Vec<Node> = vec![Node::VList(page(vec![natural_hbox(vec![
        glyph(0, 65, 110),
        glyph(0, 66, 110),
    ])]))];
    let counts = vec![COUNTS];
    let bytes = write_as(DviFormat::Xdv, &pages, &SpacedFonts, b"prelum test", &counts);
    let ops = codes(&bytes);
    assert_eq!(right_steps(&ops), vec![5, 10]);
    assert_eq!(
        ops.iter().filter(|op| matches!(op, Op::Set { .. })).count(),
        2
    );
    assert!(!ops
        .iter()
        .any(|op| matches!(op, Op::NativeFntDef { .. } | Op::SetGlyphs { .. })));
}

#[test]
fn double_runs_are_byte_identical_in_dvi_and_xdv() {
    use prelum_box::DirKind;

    fn pages(native: bool) -> Vec<VList> {
        let inner = natural_hbox(vec![
            glyph(0, 65, 100),
            Node::kern(30),
            Node::glue(Glue::new(45, 10, 5)),
            Node::special(b"color push rgb 1 0 0".to_vec()),
            Node::rule(120, 40, 0),
            Node::leaders(
                LeaderKind::Expanded,
                Glue::new(300, 0, 0),
                Node::rule(100, 40, 0),
            ),
            Node::Dir(DirKind::BeginR),
            glyph(1, 66, 80),
            Node::Dir(DirKind::EndR),
            Node::special(b"color pop".to_vec()),
        ]);
        let mut list = vec![inner];
        if native {
            list.push(Node::word(
                1,
                vec![u32::from('f'), u32::from('i')],
                vec![
                    ShapedGlyph {
                        glyph: 0x1234,
                        advance: 100,
                        x_offset: 5,
                        y_offset: -3,
                        ..ShapedGlyph::default()
                    },
                    ShapedGlyph {
                        glyph: 0x5678,
                        advance: 90,
                        ..ShapedGlyph::default()
                    },
                ],
                Dimensions::new(190, 10, 2),
                false,
            ));
        }
        let nested = hbox(list, Dimensions::new(600, 100, 20));
        vec![
            page(vec![natural_hbox(vec![
                nested,
                Node::kern(10),
                Node::rule(200, 60, 10),
            ])]),
            page(vec![hbox(
                vec![
                    Node::VList(VList::packed(
                        vec![
                            Node::rule(50, 20, 0),
                            Node::kern(15),
                            Node::rule(25, 10, 5),
                        ],
                        Target::Natural,
                        MAX_DIMEN,
                    )),
                    Node::special(b"pdf:dict /a 1 def".to_vec()),
                    glyph(0, 67, 100),
                ],
                Dimensions::new(300, 40, 10),
            )]),
        ]
    }

    for (format, native) in [(DviFormat::Dvi, false), (DviFormat::Xdv, true)] {
        let first = job_as(format, pages(native), &MixedFonts);
        let second = job_as(format, pages(native), &MixedFonts);
        assert!(!first.is_empty(), "{format:?} wrote bytes");
        assert_eq!(first, second, "{format:?} output is deterministic");
    }
}

#[test]
fn xdv_internal_image_becomes_a_pdf_image_special() {
    let payload = {
        let mut out = b"\0prelum-image\0".to_vec();
        out.push(0);
        out.extend_from_slice(&(10 * 65_536i32).to_le_bytes());
        out.extend_from_slice(&(20 * 65_536i32).to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&2i32.to_le_bytes());
        out.extend_from_slice(&7u32.to_le_bytes());
        out.extend_from_slice(b"pic.png");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(b"png");
        out
    };
    let page = page(vec![natural_hbox(vec![Node::special(payload.clone())])]);
    let xdv = job_xdv(vec![page.clone()]);
    let expected = b"pdf:image width 10pt height 20pt page 2 (pic.png)";
    assert!(
        xdv.windows(expected.len()).any(|window| window == expected),
        "XDV carries the driver image special"
    );
    assert!(
        !xdv.windows(payload.len()).any(|window| window == payload),
        "the private binary payload is not written to the DVI family"
    );
    let dvi = job(vec![page]);
    assert!(
        !dvi.windows(payload.len()).any(|window| window == payload),
        "DVI drops an image it has no opcode for"
    );
}

#[test]
fn rule_success_gleaders_align_to_the_shipped_box_origin() {
    // Both boxes start 1pt inside the page, but the gleaders of the nested
    // one are aligned to the page origin instead of the nested box's edge.
    let pattern = natural_hbox(vec![Node::rule(3 * 65_536, 100, 0)]);
    let page_for = |kind| {
        let leaders = Node::leaders(kind, Glue::new(10 * 65_536, 0, 0), pattern.clone());
        let nested = natural_hbox(vec![leaders]);
        job(vec![page(vec![natural_hbox(vec![
            Node::Kern(65_536),
            nested,
        ])])])
    };
    let normal_ops = codes(&page_for(LeaderKind::Normal));
    let global_ops = codes(&page_for(LeaderKind::Global));
    let drawn = |ops: &[Op]| {
        ops.iter()
            .filter(|op| matches!(op, Op::SetRule { .. }))
            .count()
    };
    assert_eq!(drawn(&normal_ops), 3, "leaders fill from the nested box edge");
    assert_eq!(drawn(&global_ops), 2, "gleaders align with the page origin");
    assert_eq!(right_steps(&global_ops), vec![3 * 65_536, 3 * 65_536]);
}
