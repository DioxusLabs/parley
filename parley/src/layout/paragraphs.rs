// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{boxed::Box, vec::Vec};
use core::ops::Range;

use parlance::{BaseDirection, BidiLevel, Script};
use parley_engine::{char_script, first_strong_level};

use crate::builder::RangedBuilder;
use crate::context::LayoutContext;
use crate::font::FontContext;
use crate::layout::{Alignment, AlignmentOptions, Layout, Line};
use crate::style::Brush;

/// Text laid out with a separate [`Layout`] for each paragraph.
///
/// The result is the same as when laying out all of the text with a single [`Layout`], but after a
/// change only the paragraphs affected by it are laid out again. Paragraphs end after each `\n`,
/// `\r`, `\r\n` or U+2029 PARAGRAPH SEPARATOR.
///
/// The exception is a combining character without a base character, such as one directly following
/// a newline. Its placement can differ, because it's shaped without the preceding paragraph.
///
/// Inline boxes aren't supported.
///
/// This doesn't store the text. After changing the text, call [`Self::text_replaced`], followed by
/// [`Self::update`] with the new text:
///
/// ```
/// # use parley::{FontContext, LayoutContext, ParagraphLayoutOptions, ParagraphLayouts, StyleProperty};
/// # let mut font_cx = FontContext::new();
/// # let mut layout_cx = LayoutContext::<[u8; 4]>::new();
/// let options = ParagraphLayoutOptions {
///     max_advance: Some(200.),
///     ..Default::default()
/// };
/// let mut text = String::from("One\nTwo\nThree");
/// let mut layouts = ParagraphLayouts::new();
/// layouts.update(&mut font_cx, &mut layout_cx, &text, &options, |builder, _| {
///     builder.push_default(StyleProperty::FontSize(20.));
/// });
/// assert_eq!(layouts.paragraphs().len(), 3);
///
/// // This only lays out the second paragraph.
/// text.replace_range(4..7, "2");
/// layouts.text_replaced(4..7, 1);
/// layouts.update(&mut font_cx, &mut layout_cx, &text, &options, |builder, _| {
///     builder.push_default(StyleProperty::FontSize(20.));
/// });
/// ```
///
/// To find text positions and move through the text, use [`Cursor`](crate::Cursor) and
/// [`Selection`](crate::Selection), which work with this just like they do with a [`Layout`].
#[derive(Clone, Debug)]
pub struct ParagraphLayouts<B: Brush> {
    /// These cover all of the text. Empty until the first update.
    paragraphs: Vec<ParagraphLayout<B>>,
    pending: Pending,
    /// The length the text has after applying `pending`.
    text_len: usize,
    options: ParagraphLayoutOptions,
    base_level: BidiLevel,
    fonts_revision: u64,
    width: f32,
    full_width: f32,
}

/// The changes since the last update.
#[derive(Clone, Copy, Debug)]
enum Pending {
    None,
    /// Everything between the first `unchanged_start` and last `unchanged_end` bytes changed. These
    /// can overlap.
    Range {
        unchanged_start: usize,
        unchanged_end: usize,
    },
    All,
}

/// Options for [`ParagraphLayouts::update`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParagraphLayoutOptions {
    /// The scale factor. See [`LayoutContext::ranged_builder`].
    pub scale: f32,
    /// Whether to align layout coordinates to pixel boundaries. See
    /// [`LayoutContext::ranged_builder`].
    pub quantize: bool,
    /// The base direction of the whole text.
    ///
    /// For [`BaseDirection::Auto`] this is inferred from the first strongly directional character of
    /// the whole text, rather than that of each paragraph.
    pub base_direction: BaseDirection,
    /// The width to break lines at. See [`Layout::break_all_lines`].
    pub max_advance: Option<f32>,
    /// See [`Layout::set_alignment`].
    pub alignment: Alignment,
    /// See [`Layout::set_alignment`].
    pub alignment_options: AlignmentOptions,
}

impl Default for ParagraphLayoutOptions {
    fn default() -> Self {
        Self {
            scale: 1.,
            quantize: true,
            base_direction: BaseDirection::Auto,
            max_advance: None,
            alignment: Alignment::Start,
            alignment_options: AlignmentOptions::default(),
        }
    }
}

/// One of the paragraphs of [`ParagraphLayouts`].
#[derive(Clone, Debug)]
pub struct ParagraphLayout<B: Brush> {
    // This is boxed to make it cheap to move paragraphs.
    layout: Box<Layout<B>>,
    text_start: usize,
    text_len: usize,
    first_line: usize,
    /// Block-axis coordinate of the paragraph's first line.
    block_start: f64,
    /// Block-axis coordinate following the paragraph's last line.
    block_end: f64,
    /// Whether the layout has yet to be built.
    is_stale: bool,

    /// The bidi level given by the first strongly directional character.
    first_strong_level: Option<BidiLevel>,
    /// The script of the first and last characters that have a script of their own.
    scripts: Option<[Script; 2]>,
    /// Whether the paragraph starts with a character that doesn't have a script of its own.
    needs_leading_script: bool,
    /// The script such leading characters were laid out with.
    leading_script: Option<Script>,
}

impl<B: Brush> ParagraphLayout<B> {
    /// The layout of this paragraph.
    ///
    /// Text indices in this layout are relative to the start of [`Self::text_range`], and line
    /// indices are relative to [`Self::first_line_index`]. The coordinates of its lines are
    /// relative to the whole text, so they can be used without adding an offset.
    ///
    /// The layout doesn't have the empty line that would follow the newline that ends the
    /// paragraph.
    pub fn layout(&self) -> &Layout<B> {
        &self.layout
    }

    /// The range of this paragraph in the whole text, including the newline that ends it.
    pub fn text_range(&self) -> Range<usize> {
        self.text_start..self.text_start + self.text_len
    }

    /// The index of this paragraph's first line among all lines.
    pub fn first_line_index(&self) -> usize {
        self.first_line
    }

    /// The block-axis coordinate of the start of this paragraph's first line.
    pub(crate) fn block_min_coord(&self) -> f32 {
        self.layout
            .data
            .lines
            .first()
            .map_or(0., |line| line.metrics.block_min_coord)
    }

    /// Make this the paragraph for `text`, without laying it out yet.
    fn reset(&mut self, text: &str) {
        self.text_len = text.len();
        self.is_stale = true;
        self.first_strong_level = first_strong_level(text);
        self.scripts = text
            .chars()
            .find_map(char_script)
            .and_then(|first| Some([first, text.chars().rev().find_map(char_script)?]));
        self.needs_leading_script = text
            .chars()
            .next()
            .is_some_and(|ch| char_script(ch).is_none());
    }

    fn break_lines(&mut self, options: &ParagraphLayoutOptions, is_last: bool) {
        self.layout
            .set_alignment(options.alignment, options.alignment_options);
        self.layout.break_all_lines(options.max_advance);
        if !is_last {
            self.layout.data.remove_line_after_final_newline();
        }
        self.block_start = 0.;
        self.block_end = self.block_end_from(0.);
    }

    fn set_block_start(&mut self, block_start: f64) {
        if self.block_start != block_start {
            self.layout.data.set_block_start(block_start);
            self.block_start = block_start;
            self.block_end = self.block_end_from(block_start);
        }
    }

    fn block_end_from(&self, block_start: f64) -> f64 {
        // Add up the lines one by one like the line breaker does, to get the same rounding.
        self.layout.data.lines.iter().fold(block_start, |y, line| {
            y + f64::from(line.metrics.line_height)
        })
    }
}

impl<B: Brush> Default for ParagraphLayout<B> {
    fn default() -> Self {
        Self {
            layout: Box::default(),
            text_start: 0,
            text_len: 0,
            first_line: 0,
            block_start: 0.,
            block_end: 0.,
            is_stale: true,
            first_strong_level: None,
            scripts: None,
            needs_leading_script: false,
            leading_script: None,
        }
    }
}

impl<B: Brush> ParagraphLayouts<B> {
    /// Create this without any paragraphs. The first [`Self::update`] adds them.
    pub fn new() -> Self {
        Self {
            paragraphs: Vec::new(),
            pending: Pending::All,
            text_len: 0,
            options: ParagraphLayoutOptions::default(),
            base_level: BidiLevel::new(0),
            fonts_revision: 0,
            width: 0.,
            full_width: 0.,
        }
    }

    /// The paragraphs, in text order.
    ///
    /// Following an [update](Self::update) there is at least one. If the text ends with a newline,
    /// the last one is empty.
    pub fn paragraphs(&self) -> &[ParagraphLayout<B>] {
        &self.paragraphs
    }

    /// The index of the paragraph in [`Self::paragraphs`] which contains the character at
    /// `byte_index`, or of the last paragraph if `byte_index` is at or past the end of the text.
    pub fn paragraph_index(&self, byte_index: usize) -> usize {
        self.paragraphs
            .partition_point(|paragraph| paragraph.text_start <= byte_index)
            .saturating_sub(1)
    }

    /// The lines of all paragraphs.
    ///
    /// Coordinates of the lines are relative to the whole text, but text and line indices are
    /// [relative to the paragraph](ParagraphLayout::layout).
    pub fn lines(&self) -> impl DoubleEndedIterator<Item = Line<'_, B>> + Clone + '_ {
        self.paragraphs
            .iter()
            .flat_map(|paragraph| paragraph.layout.lines())
    }

    /// The number of lines of all paragraphs.
    pub fn line_count(&self) -> usize {
        self.paragraphs
            .last()
            .map_or(0, |paragraph| paragraph.first_line + paragraph.layout.len())
    }

    /// The length of the text as of the last [update](Self::update), in bytes.
    pub fn text_len(&self) -> usize {
        self.paragraphs
            .last()
            .map_or(0, |paragraph| paragraph.text_range().end)
    }

    /// The width of the widest line, excluding hanging whitespace. See [`Layout::width`].
    pub fn width(&self) -> f32 {
        self.width
    }

    /// The width of the widest line, including hanging whitespace. See [`Layout::full_width`].
    pub fn full_width(&self) -> f32 {
        self.full_width
    }

    /// The height of all lines.
    pub fn height(&self) -> f32 {
        self.paragraphs
            .last()
            .map_or(0., |paragraph| paragraph.block_end as f32)
    }

    /// The scale factor given to the last [update](Self::update).
    pub fn scale(&self) -> f32 {
        self.options.scale
    }

    /// Whether the base direction of the text is right-to-left.
    pub fn is_rtl(&self) -> bool {
        self.base_level.is_rtl()
    }

    /// Record that `range` of the text was replaced by text that is `new_len` bytes long.
    ///
    /// This takes effect with the next [`Self::update`]. If this is called multiple times before
    /// that, each range refers to the text as it was after the previous replacement. Everything
    /// between the replacements is then also laid out again.
    ///
    /// # Panics
    ///
    /// Panics if `range` isn't within the text.
    pub fn text_replaced(&mut self, range: Range<usize>, new_len: usize) {
        if matches!(self.pending, Pending::All) {
            return;
        }
        assert!(
            range.start <= range.end && range.end <= self.text_len,
            "the replaced range {range:?} must be within the text, which has length {}",
            self.text_len
        );
        let mut start = range.start;
        let mut end = self.text_len - range.end;
        if let Pending::Range {
            unchanged_start,
            unchanged_end,
        } = self.pending
        {
            start = start.min(unchanged_start);
            end = end.min(unchanged_end);
        }
        self.pending = Pending::Range {
            unchanged_start: start,
            unchanged_end: end,
        };
        self.text_len = self.text_len - range.len() + new_len;
    }

    /// Lay out the paragraphs overlapping `range` again with the next [`Self::update`], for example
    /// because their styles changed.
    ///
    /// # Panics
    ///
    /// Panics if `range` isn't within the text.
    pub fn invalidate(&mut self, range: Range<usize>) {
        let len = range.len();
        self.text_replaced(range, len);
    }

    /// Lay out all paragraphs again with the next [`Self::update`].
    ///
    /// After this, the text passed to that update can be entirely different.
    pub fn invalidate_all(&mut self) {
        self.pending = Pending::All;
    }

    /// Bring the layouts up to date with changes to the text, styles, options and fonts.
    ///
    /// All changes to `text` since the previous update must have been recorded with
    /// [`Self::text_replaced`], and changes to its styles with [`Self::invalidate`].
    ///
    /// For each paragraph that has to be laid out again, this calls `push_styles` with the builder
    /// for its layout and the paragraph's range in `text`. Text indices passed to the builder must
    /// be relative to the start of that range. The builder's
    /// [base direction](RangedBuilder::set_base_direction) is overridden by
    /// [`ParagraphLayoutOptions::base_direction`].
    ///
    /// # Panics
    ///
    /// Panics if the length of `text` doesn't match the recorded changes.
    pub fn update(
        &mut self,
        font_cx: &mut FontContext,
        layout_cx: &mut LayoutContext<B>,
        text: &str,
        options: &ParagraphLayoutOptions,
        mut push_styles: impl FnMut(&mut RangedBuilder<'_, B>, Range<usize>),
    ) {
        font_cx.source_cache.prune(128, false);
        self.update_paragraphs(text);

        let base_level = match options.base_direction {
            BaseDirection::Auto => self
                .paragraphs
                .iter()
                .find_map(|paragraph| paragraph.first_strong_level)
                .unwrap_or(BidiLevel::new(0)),
            BaseDirection::Ltr => BidiLevel::new(0),
            BaseDirection::Rtl => BidiLevel::new(1),
        };
        let fonts_revision = font_cx.collection.revision();
        let old_options = core::mem::replace(&mut self.options, *options);
        let build_all = fonts_revision != self.fonts_revision
            || base_level != self.base_level
            || options.scale != old_options.scale
            || options.quantize != old_options.quantize;
        let break_all = options.max_advance != old_options.max_advance
            || options.alignment != old_options.alignment
            || options.alignment_options != old_options.alignment_options;
        self.fonts_revision = fonts_revision;
        self.base_level = base_level;

        // Characters without a script use that of the closest preceding character that has one, or
        // else the first one in the text. This crosses paragraph boundaries.
        let mut script = self
            .paragraphs
            .iter()
            .find_map(|paragraph| paragraph.scripts)
            .map_or(Script::from_bytes(*b"Latn"), |[first, _]| first);

        let last_index = self.paragraphs.len() - 1;
        let mut text_start = 0;
        let mut first_line = 0;
        let mut block_start = 0.;
        self.width = 0.;
        self.full_width = 0.;
        for (index, paragraph) in self.paragraphs.iter_mut().enumerate() {
            let is_last = index == last_index;
            paragraph.text_start = text_start;
            let leading_script = paragraph.needs_leading_script.then_some(script);
            if build_all || paragraph.is_stale || paragraph.leading_script != leading_script {
                let range = paragraph.text_range();
                let text = &text[range.clone()];
                let mut builder = layout_cx.ranged_builder_without_prune(
                    font_cx,
                    text,
                    options.scale,
                    options.quantize,
                );
                push_styles(&mut builder, range);
                builder.set_base_direction(if base_level.is_rtl() {
                    BaseDirection::Rtl
                } else {
                    BaseDirection::Ltr
                });
                builder.options.leading_script = leading_script;
                builder.build_into(&mut paragraph.layout, text);
                paragraph.leading_script = leading_script;
                paragraph.is_stale = false;
                paragraph.break_lines(options, is_last);
            } else if break_all {
                paragraph.break_lines(options, is_last);
            }
            paragraph.first_line = first_line;
            paragraph.set_block_start(block_start);

            if let Some([_, last]) = paragraph.scripts {
                script = last;
            }
            text_start += paragraph.text_len;
            first_line += paragraph.layout.len();
            block_start = paragraph.block_end;
            self.width = self.width.max(paragraph.layout.width());
            self.full_width = self.full_width.max(paragraph.layout.full_width());
        }

        // Without a maximum, lines are aligned within the width of the widest line of the text.
        if options.max_advance.unwrap_or(f32::MAX) >= f32::MAX {
            for paragraph in &mut self.paragraphs {
                let data = &mut paragraph.layout.data;
                if data
                    .lines
                    .first()
                    .is_some_and(|line| line.metrics.inline_max_coord != self.width)
                {
                    data.align_within(self.width);
                }
            }
        }
    }

    /// Apply the pending changes to the list of paragraphs, leaving the changed ones stale.
    fn update_paragraphs(&mut self, text: &str) {
        // The paragraphs to replace.
        let mut first = 0;
        let mut last = self.paragraphs.len();
        // The range of the new text to split into paragraphs replacing them.
        let mut start = 0;
        let mut end = text.len();

        match self.pending {
            Pending::All => {}
            Pending::None => {
                self.assert_text_len(text);
                return;
            }
            Pending::Range {
                unchanged_start,
                unchanged_end,
            } => {
                self.assert_text_len(text);
                let old_len = self.text_len();

                first = self.paragraphs[..last - 1]
                    .partition_point(|paragraph| paragraph.text_range().end <= unchanged_start);
                // A preceding `\r` may have become part of a `\r\n`.
                if first > 0 && !is_paragraph_start(text, self.paragraphs[first].text_start) {
                    first -= 1;
                }
                start = self.paragraphs[first].text_start;

                let first_unchanged = self
                    .paragraphs
                    .partition_point(|paragraph| {
                        paragraph.text_start < (old_len - unchanged_end).max(start)
                    })
                    .max(first + 1);
                for (index, paragraph) in self.paragraphs.iter().enumerate().skip(first_unchanged) {
                    let new_start = text.len() - (old_len - paragraph.text_start);
                    if new_start >= start && is_paragraph_start(text, new_start) {
                        last = index;
                        end = new_start;
                        break;
                    }
                }
            }
        }
        self.pending = Pending::None;
        self.text_len = text.len();

        let mut index = first;
        let mut added = Vec::new();
        let ends_text = last == self.paragraphs.len();
        for paragraph_text in split_paragraphs(&text[start..end], ends_text) {
            if index < last {
                self.paragraphs[index].reset(paragraph_text);
                index += 1;
            } else {
                let mut paragraph = ParagraphLayout::default();
                paragraph.reset(paragraph_text);
                added.push(paragraph);
            }
        }
        self.paragraphs.splice(index..last, added);
    }

    fn assert_text_len(&self, text: &str) {
        assert_eq!(
            text.len(),
            self.text_len,
            "the length of the text must match the recorded changes"
        );
    }
}

impl<B: Brush> Default for ParagraphLayouts<B> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a paragraph starts at `index`, i.e., whether it's at the start of the text or follows a
/// newline.
fn is_paragraph_start(text: &str, index: usize) -> bool {
    let (before, after) = text.as_bytes().split_at(index);
    before.is_empty()
        || before.ends_with(b"\n")
        || (before.ends_with(b"\r") && !after.starts_with(b"\n"))
        || before.ends_with("\u{2029}".as_bytes())
}

/// Split `text` after each newline.
///
/// If `ends_text`, whatever follows the last newline is a paragraph too, even if it's empty.
///
/// U+2028 LINE SEPARATOR also forces a line break, but the text on either side of it is still a
/// single paragraph for bidi resolution, so it can't be laid out separately.
fn split_paragraphs(text: &str, ends_text: bool) -> impl Iterator<Item = &str> {
    let mut rest = Some(text);
    core::iter::from_fn(move || {
        let text = rest?;
        let newline = text.find(['\n', '\r', '\u{2029}']);
        let Some(newline) = newline else {
            rest = None;
            return (ends_text || !text.is_empty()).then_some(text);
        };
        let len = if text[newline..].starts_with("\r\n") {
            2
        } else if text[newline..].starts_with('\u{2029}') {
            3
        } else {
            1
        };
        let (paragraph, after) = text.split_at(newline + len);
        rest = Some(after);
        Some(paragraph)
    })
}
