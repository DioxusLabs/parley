// Copyright 2025 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::BoundingBox;
use crate::layout::{Affinity, BreakReason, Cluster, ClusterSide, LayoutRef};
use crate::layout::{ClusterRef, LineRef};
use crate::style::Brush;

/// Defines a position with a text layout.
#[derive(Copy, Clone, PartialEq, Eq, Default, Debug)]
pub struct Cursor {
    pub(crate) index: usize,
    pub(crate) affinity: Affinity,
}

impl Cursor {
    /// Creates a new cursor from the given byte index and affinity.
    pub fn from_byte_index<'a, B: Brush + 'a>(
        layout: impl Into<LayoutRef<'a, B>>,
        index: usize,
        affinity: Affinity,
    ) -> Self {
        let layout = layout.into();
        if let Some(cluster) = &layout.cluster_for_byte_index(index) {
            let index = cluster.text_range().start;
            Self {
                index,
                affinity: if index != 0 {
                    affinity
                } else {
                    // There is no Upstream cluster of the 0 position so we force Downstream affinity.
                    Affinity::Downstream
                },
            }
        } else {
            Self {
                index: layout.text_len(),
                affinity: Affinity::Upstream,
            }
        }
    }

    /// Creates a new cursor from the given coordinates.
    pub fn from_point<'a, B: Brush + 'a>(
        layout: impl Into<LayoutRef<'a, B>>,
        x: f32,
        y: f32,
    ) -> Self {
        let layout = layout.into();
        let (index, affinity) = if let Some((cluster, side)) = layout.cluster_for_point(x, y) {
            let is_leading = side == ClusterSide::Left;
            if cluster.is_rtl() {
                if is_leading {
                    (cluster.text_range().end, Affinity::Upstream)
                } else {
                    (cluster.text_range().start, Affinity::Downstream)
                }
            } else {
                // We never want to position the cursor _after_ a hard
                // line since that cursor appears visually at the start
                // of the next line
                if is_leading || cluster.is_line_break() == Some(BreakReason::Explicit) {
                    (cluster.text_range().start, Affinity::Downstream)
                } else {
                    (cluster.text_range().end, Affinity::Upstream)
                }
            }
        } else {
            (layout.text_len(), Affinity::Downstream)
        };
        Self { index, affinity }
    }

    pub(crate) fn from_cluster<B: Brush>(
        layout: LayoutRef<'_, B>,
        cluster: ClusterRef<'_, B>,
        moving_right: bool,
    ) -> Self {
        Self::from_byte_index(
            layout,
            cluster.text_range().start,
            affinity_for_dir(cluster.is_rtl(), moving_right),
        )
    }

    /// Steps with `step`, stepping through [removed](crate::layout::Run::is_removed) whitespace.
    #[inline]
    fn step_skipping_removed<'a, B: Brush>(
        self,
        layout: LayoutRef<'a, B>,
        step: impl Fn(Self, LayoutRef<'a, B>, [Option<ClusterRef<'a, B>>; 2]) -> Self,
    ) -> Self {
        let mut clusters = self.visual_cluster_refs(layout);
        if !is_at_removed(&clusters) {
            return step(self, layout, clusters);
        }
        core::hint::cold_path();
        let origin = self.geometry(layout, 0.);
        let mut current = self;
        loop {
            let next = step(current, layout, clusters);
            if next == current {
                // Ran out of text without leaving the removed whitespace, so don't move the cursor.
                return self;
            }
            // TODO: Getting the visual_clusters (and the geometry) is O(n) in run length, so for a
            // run with n removed whitespace characters, this is O(n²).
            // We should instead be skipping that run entirely using a more run-native walk.
            clusters = next.visual_cluster_refs(layout);
            if !is_at_removed(&clusters) || next.geometry(layout, 0.) != origin {
                return next;
            }
            current = next;
        }
    }

    /// Returns the logical text index of the cursor.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Returns the affinity of the cursor.
    ///
    /// This defines the direction from which the cursor entered its current
    /// position and affects the visual location of the rendered cursor.
    pub fn affinity(&self) -> Affinity {
        self.affinity
    }

    /// Returns a new cursor that is guaranteed to be within the bounds of the
    /// given layout.
    #[must_use]
    pub fn refresh<'a, B: Brush + 'a>(&self, layout: impl Into<LayoutRef<'a, B>>) -> Self {
        let layout = layout.into();
        Self::from_byte_index(layout, self.index, self.affinity)
    }

    /// Returns a new cursor that is positioned at the previous cluster boundary
    /// in visual order.
    #[must_use]
    pub fn previous_visual<'a, B: Brush + 'a>(&self, layout: impl Into<LayoutRef<'a, B>>) -> Self {
        let layout = layout.into();
        self.step_skipping_removed(layout, Self::step_previous_visual)
    }

    fn step_previous_visual<'a, B: Brush>(
        self,
        layout: LayoutRef<'a, B>,
        [left, right]: [Option<ClusterRef<'a, B>>; 2],
    ) -> Self {
        if let (Some(left), Some(right)) = (&left, &right)
            && left.is_soft_line_break()
        {
            if left.is_rtl() && self.affinity == Affinity::Upstream {
                let index = if right.is_rtl() {
                    left.text_range().start
                } else {
                    left.text_range().end
                };
                return Self::from_byte_index(layout, index, Affinity::Downstream);
            } else if !left.is_rtl() && self.affinity == Affinity::Downstream {
                let index = if right.is_rtl() {
                    right.text_range().end
                } else {
                    right.text_range().start
                };
                return Self::from_byte_index(layout, index, Affinity::Upstream);
            }
        }
        if let Some(left) = left {
            let index = if left.is_rtl() {
                left.text_range().end
            } else {
                left.text_range().start
            };
            return Self::from_byte_index(layout, index, affinity_for_dir(left.is_rtl(), false));
        }
        self
    }

    /// Returns a new cursor that is positioned at the next cluster boundary
    /// in visual order.
    #[must_use]
    pub fn next_visual<'a, B: Brush + 'a>(&self, layout: impl Into<LayoutRef<'a, B>>) -> Self {
        let layout = layout.into();
        self.step_skipping_removed(layout, Self::step_next_visual)
    }

    fn step_next_visual<'a, B: Brush>(
        self,
        layout: LayoutRef<'a, B>,
        [left, right]: [Option<ClusterRef<'a, B>>; 2],
    ) -> Self {
        if let (Some(left), Some(right)) = (&left, &right) {
            if left.is_soft_line_break() {
                if left.is_rtl() && self.affinity == Affinity::Downstream {
                    let index = if right.is_rtl() {
                        right.text_range().end
                    } else {
                        right.text_range().start
                    };
                    return Self::from_byte_index(layout, index, Affinity::Upstream);
                } else if !left.is_rtl() && self.affinity == Affinity::Upstream {
                    let index = if right.is_rtl() {
                        right.text_range().end
                    } else {
                        right.text_range().start
                    };
                    return Self::from_byte_index(layout, index, Affinity::Downstream);
                }
            }
            let index = if right.is_rtl() {
                right.text_range().start
            } else {
                right.text_range().end
            };
            return Self::from_byte_index(layout, index, affinity_for_dir(right.is_rtl(), true));
        }
        if let Some(right) = right {
            let index = if right.is_rtl() {
                right.text_range().start
            } else {
                right.text_range().end
            };
            return Self::from_byte_index(layout, index, affinity_for_dir(right.is_rtl(), true));
        }
        self
    }

    /// Returns a new cursor that is positioned at the next word boundary
    /// in visual order.
    #[must_use]
    pub fn next_visual_word<'a, B: Brush + 'a>(&self, layout: impl Into<LayoutRef<'a, B>>) -> Self {
        let layout = layout.into();
        let mut cur = *self;
        loop {
            let next = cur.next_visual(layout);
            if next == cur {
                break;
            }
            cur = next;
            let [Some(left), Some(right)] = cur.visual_cluster_refs(layout) else {
                break;
            };
            if left.is_rtl() {
                if left.is_word_boundary() && !left.is_space_or_nbsp() {
                    break;
                }
            } else if right.is_word_boundary() && !left.is_space_or_nbsp() {
                break;
            }
        }
        cur
    }

    /// Returns a new cursor that is positioned at the previous word boundary
    /// in visual order.
    #[must_use]
    pub fn previous_visual_word<'a, B: Brush + 'a>(
        &self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> Self {
        let layout = layout.into();
        let mut cur = *self;
        loop {
            let next = cur.previous_visual(layout);
            if next == cur {
                break;
            }
            cur = next;
            let [Some(left), Some(right)] = cur.visual_cluster_refs(layout) else {
                break;
            };
            if left.is_rtl() {
                if left.is_word_boundary()
                    && (left.is_space_or_nbsp()
                        || (right.is_word_boundary() && !right.is_space_or_nbsp()))
                {
                    break;
                }
            } else if right.is_word_boundary() && !right.is_space_or_nbsp() {
                break;
            }
        }
        cur
    }

    /// Returns a new cursor that is positioned at the next logical start of a word, skipping over
    /// whitespace.
    ///
    /// If there's no next word, the cursor lands at the end of the text.
    #[must_use]
    pub fn next_logical_word<'a, B: Brush + 'a>(
        &self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> Self {
        let layout = layout.into();
        let [upstream, downstream] = self.logical_cluster_refs(layout);
        if let Some(mut cluster) = downstream.or(upstream) {
            // `Cluster::next_logical_word` stops at the nearest next cluster marked as word
            // boundary, which can be whitespace. We keep hopping over whitespace boundaries to land
            // on the start of the next "actual" word.
            loop {
                let Some(next) = cluster.next_logical_word() else {
                    return Self::from_byte_index(layout, usize::MAX, Affinity::Downstream);
                };
                cluster = next;
                if !cluster.first_character().is_whitespace() {
                    break;
                }
            }
            // Affine towards the word we land on (e.g., in case of jumping across a soft break, the
            // cursor is attached to the word on the next line).
            return Self::from_byte_index(layout, cluster.text_range().start, Affinity::Downstream);
        }
        *self
    }

    /// Returns a new cursor that is positioned at the previous logical start of a word, skipping
    /// over whitespace.
    ///
    /// If the cursor is currently inside a word, it lands at that word's logical start.
    #[must_use]
    pub fn previous_logical_word<'a, B: Brush + 'a>(
        &self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> Self {
        let layout = layout.into();
        let [upstream, downstream] = self.logical_cluster_refs(layout);
        if let Some(mut cluster) = downstream.or(upstream) {
            // `Cluster::previous_logical_word` stops at the nearest previous cluster marked as word
            // boundary, which can be whitespace. We keep hopping over whitespace boundaries to land
            // on the start of the preceding "actual" word.
            while let Some(prev) = cluster.previous_logical_word() {
                cluster = prev;
                if !cluster.first_character().is_whitespace() {
                    break;
                }
            }
            // Affine towards the word we land on (e.g., in case of jumping to a soft break, the
            // cursor is attached to the word on the current line).
            return Self::from_byte_index(layout, cluster.text_range().start, Affinity::Downstream);
        }
        *self
    }

    /// Returns a rectangle that represents the visual geometry of the cursor
    /// in layout space.
    ///
    /// The `width` parameter defines the width of the resulting rectangle.
    pub fn geometry<'a, B: Brush + 'a>(
        &self,
        layout: impl Into<LayoutRef<'a, B>>,
        width: f32,
    ) -> BoundingBox {
        let layout = layout.into();
        match self.visual_cluster_refs(layout) {
            [Some(left), Some(right)] => {
                if left.is_end_of_line() {
                    if left.is_soft_line_break() {
                        let (cluster, at_end) = if left.is_rtl()
                            && self.affinity == Affinity::Downstream
                            || !left.is_rtl() && self.affinity == Affinity::Upstream
                        {
                            (left, true)
                        } else {
                            (right, false)
                        };
                        cursor_rect(&cluster, at_end, width)
                    } else {
                        cursor_rect(&right, false, width)
                    }
                } else {
                    cursor_rect(&left, true, width)
                }
            }
            [Some(left), None] if left.is_hard_line_break() => last_line_cursor_rect(layout, width),
            [Some(left), _] => cursor_rect(&left, true, width),
            [_, Some(right)] => cursor_rect(&right, false, width),
            _ => last_line_cursor_rect(layout, width),
        }
    }

    /// Returns the pair of clusters that logically bound the cursor
    /// position.
    ///
    /// The order in the array is upstream followed by downstream.
    ///
    /// For [`ParagraphLayouts`](crate::ParagraphLayouts), indices obtained from the clusters are relative to
    /// their paragraph.
    pub fn logical_clusters<'a, B: Brush + 'a>(
        &self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> [Option<Cluster<'a, B>>; 2] {
        self.logical_cluster_refs(layout.into())
            .map(|cluster| cluster.map(ClusterRef::cluster))
    }

    pub(crate) fn logical_cluster_refs<'a, B: Brush>(
        self,
        layout: LayoutRef<'a, B>,
    ) -> [Option<ClusterRef<'a, B>>; 2] {
        [
            self.upstream_cluster_ref(layout),
            self.downstream_cluster_ref(layout),
        ]
    }

    /// Returns the pair of clusters that visually bound the cursor
    /// position.
    ///
    /// The order in the array is left followed by right.
    ///
    /// For [`ParagraphLayouts`](crate::ParagraphLayouts), indices obtained from the clusters are relative to
    /// their paragraph.
    pub fn visual_clusters<'a, B: Brush + 'a>(
        &self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> [Option<Cluster<'a, B>>; 2] {
        self.visual_cluster_refs(layout.into())
            .map(|cluster| cluster.map(ClusterRef::cluster))
    }

    pub(crate) fn visual_cluster_refs<'a, B: Brush>(
        self,
        layout: LayoutRef<'a, B>,
    ) -> [Option<ClusterRef<'a, B>>; 2] {
        if self.affinity == Affinity::Upstream {
            if let Some(cluster) = self.upstream_cluster_ref(layout) {
                if cluster.is_rtl() {
                    [cluster.previous_visual(), Some(cluster)]
                } else {
                    [Some(cluster), cluster.next_visual()]
                }
            } else if let Some(cluster) = self.downstream_cluster_ref(layout) {
                if cluster.is_rtl() {
                    [None, Some(cluster)]
                } else {
                    [Some(cluster), None]
                }
            } else {
                [None, None]
            }
        } else if let Some(cluster) = self.downstream_cluster_ref(layout) {
            if cluster.is_rtl() {
                [Some(cluster), cluster.next_visual()]
            } else {
                [cluster.previous_visual(), Some(cluster)]
            }
        } else if let Some(cluster) = self.upstream_cluster_ref(layout) {
            if cluster.is_rtl() {
                [None, Some(cluster)]
            } else {
                [Some(cluster), None]
            }
        } else {
            [None, None]
        }
    }

    pub(crate) fn line<B: Brush>(
        self,
        layout: LayoutRef<'_, B>,
    ) -> Option<(usize, LineRef<'_, B>)> {
        // TODO: we're determining the line for the cursor through its rendered position. In case of
        // extreme geometry (like zero line height), this won't work.
        let geometry = self.geometry(layout, 0.0);
        layout.line_for_offset(((geometry.y0 + geometry.y1) / 2.) as f32)
    }

    /// Returns the cluster that logically precedes this cursor, if any.
    ///
    /// For [`ParagraphLayouts`](crate::ParagraphLayouts), indices obtained from the cluster are relative to
    /// its paragraph.
    pub fn upstream_cluster<'a, B: Brush + 'a>(
        self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> Option<Cluster<'a, B>> {
        self.upstream_cluster_ref(layout.into())
            .map(ClusterRef::cluster)
    }

    fn upstream_cluster_ref<B: Brush>(self, layout: LayoutRef<'_, B>) -> Option<ClusterRef<'_, B>> {
        self.index
            .checked_sub(1)
            .and_then(|index| layout.cluster_for_byte_index(index))
    }

    /// Returns the cluster that logically follows this cursor, if any.
    ///
    /// For [`ParagraphLayouts`](crate::ParagraphLayouts), indices obtained from the cluster are relative to
    /// its paragraph.
    pub fn downstream_cluster<'a, B: Brush + 'a>(
        self,
        layout: impl Into<LayoutRef<'a, B>>,
    ) -> Option<Cluster<'a, B>> {
        self.downstream_cluster_ref(layout.into())
            .map(ClusterRef::cluster)
    }

    fn downstream_cluster_ref<B: Brush>(
        self,
        layout: LayoutRef<'_, B>,
    ) -> Option<ClusterRef<'_, B>> {
        layout.cluster_for_byte_index(self.index)
    }
}

// ---

/// Whether either of a cursor's [visual clusters](Cursor::visual_clusters) is
/// [removed](crate::layout::Run::is_removed) whitespace.
fn is_at_removed<B: Brush>(clusters: &[Option<ClusterRef<'_, B>>; 2]) -> bool {
    clusters
        .iter()
        .flatten()
        .any(|cluster| cluster.run().is_removed())
}

fn affinity_for_dir(is_rtl: bool, moving_right: bool) -> Affinity {
    match (is_rtl, moving_right) {
        (true, true) | (false, false) => Affinity::Downstream,
        _ => Affinity::Upstream,
    }
}

fn cursor_rect<B: Brush>(cluster: &ClusterRef<'_, B>, at_end: bool, size: f32) -> BoundingBox {
    let mut line_x = cluster.visual_offset().unwrap_or_default();
    if at_end {
        line_x += cluster.advance();
    }
    let line = cluster.line();
    let metrics = line.metrics();
    BoundingBox::new(
        line_x as f64,
        f32::min(metrics.block_min_coord, metrics.content_block_min_coord) as f64,
        (line_x + size) as f64,
        f32::max(metrics.block_max_coord, metrics.content_block_max_coord) as f64,
    )
}

fn last_line_cursor_rect<B: Brush>(layout: LayoutRef<'_, B>, size: f32) -> BoundingBox {
    if let Some(line) = layout.line(layout.line_count().saturating_sub(1)) {
        let metrics = line.metrics();
        BoundingBox::new(
            metrics.offset as f64,
            f32::min(metrics.block_min_coord, metrics.content_block_min_coord) as f64,
            (metrics.offset + size) as f64,
            f32::max(metrics.block_max_coord, metrics.content_block_max_coord) as f64,
        )
    } else {
        BoundingBox::default()
    }
}
