//! Reading DVI back: the items a page sets, and where two files differ.
//!
//! Test names follow the obligations in spec/dvi-read.allium.  The files here
//! are assembled byte by byte rather than written, because half of what the
//! reader has to accept is what pdftex writes and our writer does not.

use prelum_dvi::read::{first_divergence, read, Item, Metrics, ReadError};

/// Every character is ten units wide, except code 0, which the font has no
/// width for.
struct Widths;

impl Metrics for Widths {
    fn width(&self, name: &[u8], _size: i32, ch: u32) -> Option<i32> {
        if ch == 0 {
            None
        } else if name == b"cmr10" {
            Some(10)
        } else {
            // The other font is twice as wide, so a test can tell which
            // definition a glyph used.
            Some(20)
        }
    }
}

// ---------------------------------------------------------------- the file

fn pre(comment: &str) -> Vec<u8> {
    let mut out = vec![247, 2];
    out.extend_from_slice(&25_400_000i32.to_be_bytes());
    out.extend_from_slice(&473_628_672i32.to_be_bytes());
    out.extend_from_slice(&1000i32.to_be_bytes());
    out.push(u8::try_from(comment.len()).expect("a short comment"));
    out.extend_from_slice(comment.as_bytes());
    out
}

fn bop(counts: [i32; 10]) -> Vec<u8> {
    let mut out = vec![139];
    for count in counts {
        out.extend_from_slice(&count.to_be_bytes());
    }
    out.extend_from_slice(&(-1i32).to_be_bytes());
    out
}

fn fnt_def(id: u8, name: &str) -> Vec<u8> {
    let mut out = vec![243, id];
    out.extend_from_slice(&0x4bf1_6079u32.to_be_bytes());
    out.extend_from_slice(&655_360i32.to_be_bytes());
    out.extend_from_slice(&655_360i32.to_be_bytes());
    out.push(0);
    out.push(u8::try_from(name.len()).expect("a short name"));
    out.extend_from_slice(name.as_bytes());
    out
}

fn fnt(id: u8) -> Vec<u8> {
    vec![171 + id]
}

/// A movement of the narrowest width that holds the value, as the writer and
/// TeX both choose it.
fn movement(first: u8, by: i32) -> Vec<u8> {
    let (width, op) = if (-128..128).contains(&by) {
        (1, first)
    } else if (-32_768..32_768).contains(&by) {
        (2, first + 1)
    } else if (-8_388_608..8_388_608).contains(&by) {
        (3, first + 2)
    } else {
        (4, first + 3)
    };
    let mut out = vec![op];
    for i in (0..width).rev() {
        out.push(((by >> (8 * i)) & 0xff) as u8);
    }
    out
}

fn right(by: i32) -> Vec<u8> {
    movement(143, by)
}

fn down(by: i32) -> Vec<u8> {
    movement(157, by)
}

fn set(ch: u8) -> Vec<u8> {
    vec![ch]
}

fn rule(height: i32, width: i32) -> Vec<u8> {
    let mut out = vec![132];
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out
}

fn eop() -> Vec<u8> {
    vec![140]
}

fn post() -> Vec<u8> {
    vec![248]
}

/// A file from its pieces.
fn file(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn items(bytes: &[u8]) -> Vec<Item> {
    let document = read(bytes, &Widths).expect("the file reads");
    assert_eq!(document.pages.len(), 1, "one page");
    document.pages[0].items.clone()
}

// ------------------------------------------------------------------ rules

#[test]
fn rule_success_a_page_is_the_items_it_sets() {
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(b'A'),
        set(b'B'),
        rule(5, 100),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 0,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 10,
                v: 0
            },
            // The rule's reference point is its bottom-left corner.
            Item::Rule {
                h: 20,
                v: 0,
                width: 100,
                height: 5
            },
        ]
    );
}

#[test]
fn rule_success_a_character_advances_the_cursor() {
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(b'A'),
        set(b'B'),
        set(b'C'),
        eop(),
        post(),
    ]);
    let places: Vec<i32> = items(&bytes)
        .into_iter()
        .map(|item| match item {
            Item::Glyph { h, .. } => h,
            _ => panic!("a glyph"),
        })
        .collect();
    assert_eq!(
        places,
        vec![0, 10, 20],
        "no movement is written between them"
    );

    // A character the metrics do not know stops the reader rather than
    // placing everything after it in the wrong place.
    let unknown = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(0),
        eop(),
        post(),
    ]);
    assert_eq!(
        read(&unknown, &Widths),
        Err(ReadError::NoWidth {
            font: b"cmr10".to_vec(),
            ch: 0
        })
    );
}

#[test]
fn rule_success_a_push_saves_and_a_pop_restores() {
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        right(100),
        vec![141], // push
        right(50),
        set(b'A'),
        vec![142], // pop
        set(b'B'),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 150,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 100,
                v: 0
            },
        ]
    );
}

#[test]
fn rule_success_a_movement_may_be_reused() {
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        movement(148, 30), // w1: set w and move by it
        set(b'A'),
        vec![147], // w0: move by w again
        set(b'B'),
        movement(162, 40), // y1: set y and move by it
        set(b'C'),
        vec![161], // y0: move down by y again
        set(b'D'),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 30,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 70,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'C'),
                h: 80,
                v: 40
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'D'),
                h: 90,
                v: 80
            },
        ]
    );
}

#[test]
fn rule_success_a_right_does_not_set_w() {
    // Only w1..w4 change w (dvitype.web:521).  A right moves, and a w0 that
    // follows moves by whatever w was before, which here is nothing.
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        right(30),
        set(b'A'),
        vec![147], // w0
        set(b'B'),
        down(40),
        set(b'C'),
        vec![161], // y0
        set(b'D'),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 30,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 40,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'C'),
                h: 50,
                v: 40
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'D'),
                h: 60,
                v: 40
            },
        ]
    );
}

#[test]
fn rule_failure_a_right_does_not_set_w_1() {
    // w1 sets w, and the w0 that follows moves by it again.
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        movement(148, 30), // w1 30
        set(b'A'),
        vec![147], // w0
        set(b'B'),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 30,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 70,
                v: 0
            },
        ]
    );
}

#[test]
fn rule_success_a_pop_restores_the_registers() {
    // A push saves w, x, y and z as well as the position, so a movement
    // inside a box cannot change what a w0 outside it means
    // (dvitype.web:499).
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        movement(148, 30), // w1 30
        set(b'A'),
        vec![141],         // push
        movement(148, 50), // w1 50 inside the box
        vec![142],         // pop: w is 30 again
        set(b'B'),
        vec![147], // w0: 30, not 50
        set(b'C'),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 30,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 40,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'C'),
                h: 80,
                v: 0
            },
        ]
    );
}

#[test]
fn rule_success_a_font_number_selects_its_definition() {
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt_def(1, "cmtt10"),
        fnt(1),
        set(b'A'),
        eop(),
        post(),
    ]);
    let document = read(&bytes, &Widths).expect("the file reads");
    assert_eq!(
        document.pages[0].items[0],
        Item::Glyph {
            font: 1,
            ch: u32::from(b'A'),
            h: 0,
            v: 0
        }
    );
    assert_eq!(
        document.fonts[0].as_ref().expect("a definition").name,
        b"cmr10"
    );
    assert_eq!(
        document.fonts[1].as_ref().expect("a definition").name,
        b"cmtt10"
    );
}

#[test]
fn rule_success_an_unsigned_quantity_is_read_unsigned() {
    // The first thing pgf writes is a 200-byte PostScript header as a
    // \special.  Read with the signed quantity reader its length is -56,
    // and the file is rejected as "not a DVI file".
    let mut xxx = vec![239, 200]; // xxx1, 200 bytes
    xxx.extend_from_slice(&[b'x'; 200]);
    let bytes = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(200, "cmr10"),
        vec![235, 200], // fnt1, the font id 200
        vec![128, 200], // set1, the character code 200
        xxx,
        eop(),
        post(),
    ]);
    let document = read(&bytes, &Widths).expect("the file reads");
    assert_eq!(
        document.fonts[200].as_ref().expect("a definition").name,
        b"cmr10"
    );
    assert_eq!(
        document.pages[0].items[0],
        Item::Glyph {
            font: 200,
            ch: 200,
            h: 0,
            v: 0
        }
    );
}

#[test]
fn rule_success_the_first_divergence_is_a_page_and_an_item() {
    let one = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(b'A'),
        set(b'B'),
        eop(),
        post(),
    ]);
    let other = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(b'A'),
        set(b'C'),
        eop(),
        post(),
    ]);
    let a = read(&one, &Widths).expect("the file reads");
    let b = read(&other, &Widths).expect("the file reads");
    assert_eq!(
        first_divergence(&a, &a),
        None,
        "a file does not differ from itself"
    );
    assert_eq!(
        first_divergence(&a, &b),
        Some(prelum_dvi::Divergence {
            page: 0,
            item: 1,
            ours: Some(Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 10,
                v: 0
            }),
            theirs: Some(Item::Glyph {
                font: 0,
                ch: u32::from(b'C'),
                h: 10,
                v: 0
            }),
        })
    );
}

#[test]
fn a_font_numbered_differently_is_the_same_font() {
    // The same page, with cmr10 as 0 in one file and as 31 in the other, as
    // pdftex would number it from the format.
    let ours = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(b'A'),
        eop(),
        post(),
    ]);
    let theirs = file(&[
        pre("test"),
        bop([0; 10]),
        fnt_def(31, "cmr10"),
        fnt(31),
        set(b'A'),
        eop(),
        post(),
    ]);
    let a = read(&ours, &Widths).expect("the file reads");
    let b = read(&theirs, &Widths).expect("the file reads");
    assert_eq!(first_divergence(&a, &b), None);
}

#[test]
fn rule_success_the_preamble_must_be_dvis() {
    assert_eq!(read(&[0; 20], &Widths), Err(ReadError::NotDvi));
    let mut other_units = pre("test");
    other_units[2..6].copy_from_slice(&25_400_001i32.to_be_bytes());
    assert_eq!(read(&other_units, &Widths), Err(ReadError::NotDvi));
}

#[test]
fn rule_success_a_truncated_file_is_an_error() {
    // No postamble.
    assert_eq!(read(&pre("test"), &Widths), Err(ReadError::Truncated));
    // A page that never ended.
    let unterminated = file(&[pre("test"), bop([0; 10])]);
    assert_eq!(read(&unterminated, &Widths), Err(ReadError::Truncated));
    // An opcode with no meaning here.
    let unknown = file(&[pre("test"), vec![250]]);
    assert_eq!(read(&unknown, &Widths), Err(ReadError::UnknownOpcode(250)));
}

/// The writer's own file reads back as the items it set.
#[test]
fn a_written_page_reads_back() {
    use prelum_box::{Dimensions, HList, Node, Target, VList, MAX_DIMEN};
    use prelum_dvi::{write, FontDef, FontTable};

    struct Fonts;
    impl FontTable for Fonts {
        fn def(&self, _font: u16) -> Option<FontDef> {
            Some(FontDef {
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

    let list = vec![
        Node::glyph(0, u32::from(b'A'), Dimensions::new(10, 0, 0)),
        Node::kern(5),
        Node::glyph(0, u32::from(b'B'), Dimensions::new(10, 0, 0)),
    ];
    let dims = HList::natural(&list);
    let hlist = HList {
        list,
        dims,
        shift: 0,
        setting: Default::default(),
    };
    let page = VList::packed(vec![Node::HList(hlist)], Target::Natural, MAX_DIMEN);
    let bytes = write(&[Node::VList(page)], &Fonts, b"test", &[[0; 10]]);

    assert_eq!(
        items(&bytes),
        vec![
            Item::Glyph {
                font: 0,
                ch: u32::from(b'A'),
                h: 0,
                v: 0
            },
            Item::Glyph {
                font: 0,
                ch: u32::from(b'B'),
                h: 15,
                v: 0
            },
        ]
    );
}

#[test]
fn rule_success_an_xdv_with_classic_tfm_font_reads() {
    // XDV writes TFM fonts as ordinary fnt_def/set_char (only native
    // OpenType fonts use define_native_font), so the DVI reader accepts that
    // page shape under the XDV preamble id 7 as well.
    let mut preamble = pre("xdv");
    preamble[1] = 7;
    let bytes = file(&[
        preamble,
        bop([0; 10]),
        fnt_def(0, "cmr10"),
        fnt(0),
        set(b'H'),
        eop(),
        post(),
    ]);
    assert_eq!(
        items(&bytes),
        vec![Item::Glyph {
            font: 0,
            ch: u32::from(b'H'),
            h: 0,
            v: 0
        }]
    );
}
