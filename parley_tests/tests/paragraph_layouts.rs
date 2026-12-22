// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Tests that [`ParagraphLayouts`] matches laying out the same text with a single [`Layout`].

use std::fmt::Debug;
use std::ops::Range;

use parley::{
    Affinity, Alignment, AlignmentOptions, BaseDirection, Cursor, FontContext, FontFamily, Layout,
    LayoutContext, LayoutRef, Line, ParagraphLayoutOptions, ParagraphLayouts, PositionedLayoutItem,
    RangedBuilder, Selection, StyleProperty,
};

use crate::util::ColorBrush;
use crate::util::env::{FONT_FAMILY_LIST, create_font_context};

const PIECES: &[&str] = &[
    "\n",
    "\n",
    "\n",
    "\r",
    "\r\n",
    "\u{2028}",
    "\u{2029}",
    " ",
    " ",
    "  ",
    "a",
    "fi",
    "Hello",
    "word",
    "don't",
    "12",
    "3.5",
    "(",
    ")",
    "-",
    "!",
    "é",
    "e\u{301}",
    "\u{301}",
    "\u{200d}",
    "مرحبا",
    "ب",
    "שלום",
    "١٢",
    "中文",
    "，",
    "「",
    "」",
    "\u{2067}",
    "\u{2069}",
    "\u{202e}",
    "\u{202c}",
    "\t",
    "\u{ad}",
    "\u{85}",
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, max: usize) -> usize {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as usize) % max
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn text(&mut self, max_pieces: usize) -> String {
        (0..self.below(max_pieces + 1))
            .map(|_| self.pick(PIECES))
            .collect()
    }

    fn char_boundary(&mut self, text: &str) -> usize {
        text.floor_char_boundary(self.below(text.len() + 1))
    }

    fn range(&mut self, text: &str) -> Range<usize> {
        let [a, b] = [self.char_boundary(text), self.char_boundary(text)];
        a.min(b)..a.max(b)
    }

    fn options(&mut self) -> ParagraphLayoutOptions {
        ParagraphLayoutOptions {
            scale: self.pick(&[1., 1., 1.5]),
            quantize: self.below(3) != 0,
            base_direction: self.pick(&[
                BaseDirection::Auto,
                BaseDirection::Auto,
                BaseDirection::Ltr,
                BaseDirection::Rtl,
            ]),
            max_advance: self.pick(&[None, Some(60.), Some(120.)]),
            alignment: self.pick(&[
                Alignment::Start,
                Alignment::End,
                Alignment::Center,
                Alignment::Justify,
            ]),
            alignment_options: AlignmentOptions::default(),
        }
    }
}

/// Style the part of the text in `paragraph`, with `underline` underlined.
fn push_styles(
    builder: &mut RangedBuilder<'_, ColorBrush>,
    paragraph: Range<usize>,
    underline: &Range<usize>,
) {
    builder.push_default(FontFamily::List(FONT_FAMILY_LIST.into()));
    builder.push_default(StyleProperty::FontSize(17.));
    let start = underline.start.max(paragraph.start);
    let end = underline.end.min(paragraph.end);
    if start < end {
        builder.push(
            StyleProperty::Underline(true),
            start - paragraph.start..end - paragraph.start,
        );
    }
}

fn single_layout(
    font_cx: &mut FontContext,
    layout_cx: &mut LayoutContext<ColorBrush>,
    text: &str,
    options: &ParagraphLayoutOptions,
    underline: &Range<usize>,
) -> Layout<ColorBrush> {
    let mut builder = layout_cx.ranged_builder(font_cx, text, options.scale, options.quantize);
    push_styles(&mut builder, 0..text.len(), underline);
    builder.set_base_direction(options.base_direction);
    let mut layout = builder.build(text);
    layout.set_alignment(options.alignment, options.alignment_options);
    layout.break_all_lines(options.max_advance);
    layout
}

/// Everything about a line that affects how it's drawn.
fn describe_line(line: &Line<'_, ColorBrush>, text_start: usize) -> impl PartialEq + Debug + use<> {
    // This doesn't include how the glyphs are divided into runs, because that can depend on
    // invisible characters on the previous line.
    let glyphs: Vec<_> = line
        .items()
        .flat_map(|item| {
            let PositionedLayoutItem::GlyphRun(run) = item else {
                unreachable!("there are no inline boxes");
            };
            let font = run.run().font().data.id();
            let is_underlined = run.style().underline.is_some();
            run.positioned_glyphs()
                .map(move |glyph| (font, is_underlined, glyph.id, glyph.x, glyph.y))
        })
        .collect();
    let range = line.text_range();
    (
        range.start + text_start..range.end + text_start,
        line.break_reason(),
        *line.metrics(),
        glyphs,
    )
}

/// The results of everything that moves `cursor`, or that depends on its position.
fn describe_cursor(
    layout: LayoutRef<'_, ColorBrush>,
    cursor: Cursor,
    other: Cursor,
    compare_visual_words: bool,
) -> impl PartialEq + Debug + use<> {
    let selection = Selection::new(other, cursor);
    (
        cursor,
        cursor.geometry(layout, 1.),
        [
            cursor.previous_visual(layout),
            cursor.next_visual(layout),
            cursor.previous_logical_word(layout),
            cursor.next_logical_word(layout),
        ],
        // TODO: These can loop forever at soft line breaks in bidirectional text.
        compare_visual_words.then(|| {
            [
                cursor.previous_visual_word(layout),
                cursor.next_visual_word(layout),
            ]
        }),
        [
            selection.previous_visual(layout, false),
            selection.next_visual(layout, false),
            selection.previous_line(layout, false),
            selection.next_line(layout, true),
            selection.line_start(layout, false),
            selection.line_end(layout, false),
            selection.hard_line_start(layout, false),
            selection.hard_line_end(layout, false),
        ],
        selection.geometry(layout),
    )
}

fn describe_point(layout: LayoutRef<'_, ColorBrush>, x: f32, y: f32) -> impl PartialEq + Debug {
    [
        Selection::from_point(layout, x, y),
        Selection::word_from_point(layout, x, y),
        Selection::line_from_point(layout, x, y),
        Selection::hard_line_from_point(layout, x, y),
    ]
}

fn assert_same(
    paragraphs: &ParagraphLayouts<ColorBrush>,
    single: &Layout<ColorBrush>,
    text: &str,
    rng: &mut Rng,
    context: &str,
) {
    assert_eq!(paragraphs.line_count(), single.len(), "{context}");
    assert_eq!(paragraphs.text_len(), text.len(), "{context}");
    assert_eq!(paragraphs.width(), single.width(), "{context}");
    assert_eq!(paragraphs.full_width(), single.full_width(), "{context}");
    assert_eq!(paragraphs.height(), single.height(), "{context}");
    assert_eq!(paragraphs.is_rtl(), single.is_rtl(), "{context}");

    let text_starts = paragraphs.paragraphs().iter().flat_map(|paragraph| {
        paragraph
            .layout()
            .lines()
            .map(|_| paragraph.text_range().start)
    });
    for (index, ((a, start), b)) in paragraphs
        .lines()
        .zip(text_starts)
        .zip(single.lines())
        .enumerate()
    {
        assert_eq!(
            describe_line(&a, start),
            describe_line(&b, 0),
            "line {index}, {context}"
        );
    }

    let other = rng.char_boundary(text);
    for (index, _) in text.char_indices().chain([(text.len(), ' ')]) {
        for affinity in [Affinity::Upstream, Affinity::Downstream] {
            let [a, b] = [LayoutRef::from(paragraphs), LayoutRef::from(single)].map(|layout| {
                describe_cursor(
                    layout,
                    Cursor::from_byte_index(layout, index, affinity),
                    Cursor::from_byte_index(layout, other, Affinity::Downstream),
                    single.layout_max_advance() >= f32::MAX,
                )
            });
            assert_eq!(a, b, "cursor at {index} {affinity:?}, {context}");
        }
    }

    for line in single.lines() {
        let y = (line.metrics().block_min_coord + line.metrics().block_max_coord) / 2.;
        for x in [-5., 1., 25., 61., 500.] {
            assert_eq!(
                describe_point(paragraphs.into(), x, y),
                describe_point(single.into(), x, y),
                "point {x}, {y}, {context}"
            );
        }
    }
    for y in [-5., single.height() + 5.] {
        assert_eq!(
            describe_point(paragraphs.into(), 25., y),
            describe_point(single.into(), 25., y),
            "point 25, {y}, {context}"
        );
    }
}

/// Whether `text` has a combining character that doesn't follow a letter or digit.
///
/// How these are laid out depends on the characters before them, even across a newline. In
/// particular, a single layout puts a combining character that follows a newline on the line of that
/// newline. With separate layouts it's at the start of the next line.
fn has_isolated_mark(text: &str) -> bool {
    const MARKS: [char; 2] = ['\u{301}', '\u{200d}'];
    let mut previous = '\n';
    text.chars().any(|ch| {
        let is_isolated =
            MARKS.contains(&ch) && !previous.is_alphanumeric() && !MARKS.contains(&previous);
        previous = ch;
        is_isolated
    })
}

#[test]
fn paragraph_layouts_match_single_layout_after_random_edits() {
    let mut font_cx = create_font_context();
    let mut layout_cx = LayoutContext::new();
    for seed in 1..=10 {
        let mut rng = Rng(seed);
        let mut text = rng.text(30);
        let mut options = rng.options();
        let mut underline = 0..0;
        let mut paragraphs = ParagraphLayouts::new();
        for step in 0..12 {
            for _ in 0..rng.pick(&[1, 1, 1, 0, 2]) {
                paragraphs.invalidate(underline);
                let mut range = rng.range(&text);
                if rng.below(3) != 0 {
                    range.end = range.start;
                }
                let new = rng.text(3);
                text.replace_range(range.clone(), &new);
                paragraphs.text_replaced(range, new.len());
                underline = if rng.below(3) == 0 {
                    rng.range(&text)
                } else {
                    0..0
                };
                paragraphs.invalidate(underline.clone());
            }
            let context = format!("seed {seed}, step {step}, {options:?}, {text:?}");
            paragraphs.update(
                &mut font_cx,
                &mut layout_cx,
                &text,
                &options,
                |builder, paragraph| push_styles(builder, paragraph, &underline),
            );
            if !has_isolated_mark(&text) {
                let single =
                    single_layout(&mut font_cx, &mut layout_cx, &text, &options, &underline);
                assert_same(&paragraphs, &single, &text, &mut rng, &context);
            }

            if rng.below(4) == 0 {
                options = rng.options();
            }
        }
    }
}

#[test]
#[expect(
    clippy::single_range_in_vec_init,
    reason = "these are lists of paragraph ranges"
)]
fn paragraph_layouts_only_lay_out_changed_paragraphs() {
    let mut font_cx = create_font_context();
    let mut layout_cx = LayoutContext::<ColorBrush>::new();
    let mut paragraphs = ParagraphLayouts::new();
    let mut options = ParagraphLayoutOptions::default();
    let mut text = String::from("ab\ncd\r\nef\u{2028}gh\n");
    let mut update = |paragraphs: &mut ParagraphLayouts<_>, text: &str, options: &_| {
        let mut laid_out = Vec::new();
        paragraphs.update(&mut font_cx, &mut layout_cx, text, options, |_, range| {
            laid_out.push(range);
        });
        laid_out
    };

    assert_eq!(
        update(&mut paragraphs, &text, &options),
        [0..3, 3..7, 7..15, 15..15]
    );
    assert_eq!(update(&mut paragraphs, &text, &options), []);

    let mut replace = |range: Range<usize>, new: &str, expected: &[Range<usize>]| {
        text.replace_range(range.clone(), new);
        paragraphs.text_replaced(range, new.len());
        assert_eq!(
            update(&mut paragraphs, &text, &options),
            expected,
            "{text:?}"
        );
    };
    // Insert a character.
    replace(4..4, "x", &[3..8]);
    // Split a paragraph.
    replace(4..4, "\n", &[3..5, 5..9]);
    // Join two paragraphs.
    replace(4..5, "", &[3..8]);
    // Split `\r\n`, and join it again.
    replace(7..7, "y", &[3..7, 7..9]);
    replace(7..8, "", &[3..8]);
    // Append to the last paragraph.
    replace(16..16, "z", &[16..17]);

    // This only breaks lines again.
    options.max_advance = Some(10.);
    assert_eq!(update(&mut paragraphs, &text, &options), []);
    options.scale = 2.;
    assert_eq!(update(&mut paragraphs, &text, &options).len(), 4);
}
