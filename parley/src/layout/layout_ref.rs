// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::layout::{
    BreakReason, Cluster, ClusterSide, Layout, Line, LineMetrics, ParagraphLayout, ParagraphLayouts,
};
use crate::style::Brush;

use core::ops::{Deref, Range};

/// A reference to laid out text: either a single [`Layout`], or [`ParagraphLayouts`].
///
/// [`Cursor`](crate::Cursor) and [`Selection`](crate::Selection) work with either.
#[derive(Debug)]
pub struct LayoutRef<'a, B: Brush>(Inner<'a, B>);

#[derive(Debug)]
enum Inner<'a, B: Brush> {
    Layout(&'a Layout<B>),
    Paragraphs(&'a [ParagraphLayout<B>]),
}

// These are `Copy` and `Clone` regardless of `B`.
impl<B: Brush> Copy for LayoutRef<'_, B> {}
impl<B: Brush> Clone for LayoutRef<'_, B> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<B: Brush> Copy for Inner<'_, B> {}
impl<B: Brush> Clone for Inner<'_, B> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, B: Brush> From<&'a Layout<B>> for LayoutRef<'a, B> {
    fn from(layout: &'a Layout<B>) -> Self {
        Self(Inner::Layout(layout))
    }
}

impl<'a, B: Brush> From<&'a ParagraphLayouts<B>> for LayoutRef<'a, B> {
    fn from(layouts: &'a ParagraphLayouts<B>) -> Self {
        Self(Inner::Paragraphs(layouts.paragraphs()))
    }
}

/// A single layout within a [`LayoutRef`], and its position in the whole.
struct Part<'a, B: Brush> {
    layout: &'a Layout<B>,
    text_start: usize,
    first_line: usize,
}

impl<'a, B: Brush> LayoutRef<'a, B> {
    fn part(self, index: usize) -> Option<Part<'a, B>> {
        match self.0 {
            Inner::Layout(layout) => (index == 0).then_some(Part {
                layout,
                text_start: 0,
                first_line: 0,
            }),
            Inner::Paragraphs(paragraphs) => paragraphs.get(index).map(|paragraph| Part {
                layout: paragraph.layout(),
                text_start: paragraph.text_range().start,
                first_line: paragraph.first_line_index(),
            }),
        }
    }

    /// The index of the last part for which `starts_at_or_before` holds, or the first if there are
    /// none.
    fn partition_parts(self, starts_at_or_before: impl Fn(&ParagraphLayout<B>) -> bool) -> usize {
        match self.0 {
            Inner::Layout(_) => 0,
            Inner::Paragraphs(paragraphs) => paragraphs
                .partition_point(starts_at_or_before)
                .saturating_sub(1),
        }
    }

    /// The length of the text, in bytes.
    pub(crate) fn text_len(self) -> usize {
        match self.0 {
            Inner::Layout(layout) => layout.text_len(),
            Inner::Paragraphs(paragraphs) => paragraphs
                .last()
                .map_or(0, |paragraph| paragraph.text_range().end),
        }
    }

    /// The number of lines.
    pub(crate) fn line_count(self) -> usize {
        match self.0 {
            Inner::Layout(layout) => layout.len(),
            Inner::Paragraphs(paragraphs) => paragraphs.last().map_or(0, |paragraph| {
                paragraph.first_line_index() + paragraph.layout().len()
            }),
        }
    }

    /// The line at `index`.
    pub(crate) fn line(self, index: usize) -> Option<LineRef<'a, B>> {
        let part_index = self.partition_parts(|paragraph| paragraph.first_line_index() <= index);
        let part = self.part(part_index)?;
        let line = part.layout.get(index - part.first_line)?;
        Some(LineRef {
            line,
            layout: self,
            part_index,
            text_start: part.text_start,
        })
    }

    /// The index of the line at block-axis coordinate `offset`, and that line.
    ///
    /// See [`Layout::line_for_offset`].
    pub(crate) fn line_for_offset(self, offset: f32) -> Option<(usize, LineRef<'a, B>)> {
        let part_index = self.part_index_for_offset(offset);
        let part = self.part(part_index)?;
        let (index, line) = part.layout.line_for_offset(offset)?;
        let line = LineRef {
            line,
            layout: self,
            part_index,
            text_start: part.text_start,
        };
        Some((part.first_line + index, line))
    }

    fn part_index_for_offset(self, offset: f32) -> usize {
        self.partition_parts(|paragraph| paragraph.block_min_coord() <= offset)
    }

    /// See [`Cluster::from_byte_index`].
    pub(crate) fn cluster_for_byte_index(self, index: usize) -> Option<ClusterRef<'a, B>> {
        let part_index = self.partition_parts(|paragraph| paragraph.text_range().start <= index);
        let part = self.part(part_index)?;
        let cluster = Cluster::from_byte_index(part.layout, index - part.text_start)?;
        Some(self.cluster_ref(cluster, part_index, part.text_start))
    }

    /// See [`Cluster::from_point`].
    pub(crate) fn cluster_for_point(
        self,
        x: f32,
        y: f32,
    ) -> Option<(ClusterRef<'a, B>, ClusterSide)> {
        let part_index = self.part_index_for_offset(y);
        let part = self.part(part_index)?;
        let (cluster, side) = Cluster::from_point(part.layout, x, y)?;
        Some((self.cluster_ref(cluster, part_index, part.text_start), side))
    }

    fn cluster_ref(
        self,
        cluster: Cluster<'a, B>,
        part_index: usize,
        text_start: usize,
    ) -> ClusterRef<'a, B> {
        ClusterRef {
            cluster,
            layout: self,
            part_index,
            text_start,
        }
    }
}

/// A line within a [`LayoutRef`].
pub(crate) struct LineRef<'a, B: Brush> {
    line: Line<'a, B>,
    layout: LayoutRef<'a, B>,
    part_index: usize,
    text_start: usize,
}

impl<'a, B: Brush> LineRef<'a, B> {
    pub(crate) fn metrics(&self) -> &'a LineMetrics {
        self.line.metrics()
    }

    pub(crate) fn break_reason(&self) -> BreakReason {
        self.line.break_reason()
    }

    /// The range of the line in the whole text.
    pub(crate) fn text_range(&self) -> Range<usize> {
        offset_range(self.line.text_range(), self.text_start)
    }

    /// The clusters of all runs in the line, in visual order.
    pub(crate) fn visual_clusters(&self) -> impl Iterator<Item = ClusterRef<'a, B>> {
        self.line
            .runs()
            .flat_map(|run| run.visual_clusters())
            .map(|cluster| {
                self.layout
                    .cluster_ref(cluster, self.part_index, self.text_start)
            })
    }
}

/// A cluster within a [`LayoutRef`].
///
/// Everything on this type that depends on text outside the cluster's own layout shadows the method
/// of [`Cluster`] with the same name.
pub(crate) struct ClusterRef<'a, B: Brush> {
    cluster: Cluster<'a, B>,
    layout: LayoutRef<'a, B>,
    part_index: usize,
    text_start: usize,
}

impl<B: Brush> Copy for ClusterRef<'_, B> {}
impl<B: Brush> Clone for ClusterRef<'_, B> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, B: Brush> Deref for ClusterRef<'a, B> {
    type Target = Cluster<'a, B>;

    fn deref(&self) -> &Self::Target {
        &self.cluster
    }
}

impl<'a, B: Brush> ClusterRef<'a, B> {
    pub(crate) fn cluster(self) -> Cluster<'a, B> {
        self.cluster
    }

    /// The range of the cluster in the whole text.
    pub(crate) fn text_range(&self) -> Range<usize> {
        offset_range(self.cluster.text_range(), self.text_start)
    }

    fn next_logical(&self) -> Option<Self> {
        match self.cluster.next_logical() {
            Some(cluster) => Some(Self { cluster, ..*self }),
            None => self.layout.cluster_for_byte_index(self.text_range().end),
        }
    }

    fn previous_logical(&self) -> Option<Self> {
        match self.cluster.previous_logical() {
            Some(cluster) => Some(Self { cluster, ..*self }),
            None => self
                .layout
                .cluster_for_byte_index(self.text_range().start.checked_sub(1)?),
        }
    }

    /// See [`Cluster::next_visual`].
    pub(crate) fn next_visual(&self) -> Option<Self> {
        if let Some(cluster) = self.cluster.next_visual() {
            return Some(Self { cluster, ..*self });
        }
        let part_index = self.part_index + 1;
        let part = self.layout.part(part_index)?;
        let cluster = part
            .layout
            .lines()
            .flat_map(|line| line.runs())
            .find_map(|run| run.visual_clusters().next())?;
        Some(
            self.layout
                .cluster_ref(cluster, part_index, part.text_start),
        )
    }

    /// See [`Cluster::previous_visual`].
    pub(crate) fn previous_visual(&self) -> Option<Self> {
        if let Some(cluster) = self.cluster.previous_visual() {
            return Some(Self { cluster, ..*self });
        }
        let part_index = self.part_index.checked_sub(1)?;
        let part = self.layout.part(part_index)?;
        let cluster = part.layout.lines().rev().find_map(|line| {
            (0..line.len())
                .rev()
                .filter_map(|index| line.item(index))
                .find_map(|run| run.visual_clusters_rev().next())
        })?;
        Some(
            self.layout
                .cluster_ref(cluster, part_index, part.text_start),
        )
    }

    /// See [`Cluster::next_logical_word`].
    pub(crate) fn next_logical_word(&self) -> Option<Self> {
        core::iter::successors(self.next_logical(), Self::next_logical)
            .find(|cluster| cluster.is_word_boundary())
    }

    /// See [`Cluster::previous_logical_word`].
    pub(crate) fn previous_logical_word(&self) -> Option<Self> {
        core::iter::successors(self.previous_logical(), Self::previous_logical)
            .find(|cluster| cluster.is_word_boundary())
    }
}

fn offset_range(range: Range<usize>, offset: usize) -> Range<usize> {
    range.start + offset..range.end + offset
}
