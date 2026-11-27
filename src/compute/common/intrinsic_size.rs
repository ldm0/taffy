//! Resolution of intrinsic inline-size keywords.
//!
//! `Dimension::min_content()`, `max_content()`, and `fit_content()` cannot be
//! reduced by the ordinary length/percentage resolver: their used value comes
//! from content-size layout of the same box. Keep that recursion at the tree
//! seam so every formatting context uses the same pass-local cache and no
//! retained intrinsic-size state is required.

use super::aspect_ratio::ResolvedAxisConstraints;
use crate::geometry::Size;
use crate::style::{AvailableSpace, CoreStyle, Dimension};
use crate::tree::{
    ChildLayoutInput, IntrinsicSizeResult, LayoutInput, LayoutPartialTree, LayoutPartialTreeExt, RequestedAxis,
    SizingMode,
};
use crate::util::{MaybeMath, MaybeResolve, ResolveOrZero};
use crate::{BoxSizing, LogicalSize, ResolvedAspectRatio, WritingMode};

/// Measure one intrinsic inline-size contribution for a node.
fn measure_intrinsic_width(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
    constraint: AvailableSpace,
) -> IntrinsicSizeResult {
    let (height, height_is_definite, depends_on_block_constraints) =
        if let Some(height) = inputs.known_dimensions.height {
            (Some(height), inputs.known_dimensions_are_definite.height, false)
        } else {
            // A width keyword measures content, but descendants can still
            // resolve percentages against the box's definite authored height.
            let style = tree.get_core_container_style(node_id);
            let height = style.size().height;
            let min_height = Dimension::from(style.min_size().height);
            let max_height = Dimension::from(style.max_size().height);
            let resolve = |size: Dimension| size.maybe_resolve(inputs.parent_size.height, |v, b| tree.calc(v, b));
            let border_box_height = resolve(height).map(|height| {
                let percentage_basis =
                    inputs.constraint_space(tree.get_writing_mode(node_id)).margin_padding_percentage_basis();
                let padding = style.padding().resolve_or_zero(percentage_basis, |v, b| tree.calc(v, b));
                let border = style.border().resolve_or_zero(percentage_basis, |v, b| tree.calc(v, b));
                let inset = (padding + border).vertical_axis_sum();
                let adjustment = if style.box_sizing() == BoxSizing::ContentBox { inset } else { 0.0 };
                (height + adjustment)
                    .maybe_clamp(
                        resolve(min_height).map(|size| size + adjustment),
                        resolve(max_height).map(|size| size + adjustment),
                    )
                    .max(inset)
            });
            let depends = [height, min_height, max_height].into_iter().any(Dimension::may_have_percentage_dependence);
            (border_box_height, border_box_height.is_some(), depends)
        };
    let mut probe = ChildLayoutInput::new(
        Size { width: None, height },
        inputs.parent_size,
        inputs.parent_writing_mode,
        Size { width: constraint, height: inputs.available_space.height },
        SizingMode::ContentSize,
        inputs.vertical_margins_are_collapsible,
    );
    probe.definite_dimensions.height = height.filter(|_| height_is_definite);
    let mut result = tree.measure_child_size_with_metadata(node_id, probe, RequestedAxis::Horizontal);
    result.depends_on_block_constraints |= depends_on_block_constraints;
    result
}

/// One resolved intrinsic width together with cache dependency metadata.
#[derive(Clone, Copy, Debug, Default)]
struct IntrinsicWidthValue {
    /// Resolved border-box width, or `None` when the value is not intrinsic.
    value: Option<f32>,
    /// Whether measuring the value observed a block-constraint dependency.
    depends_on_block_constraints: bool,
}

/// Resolve a horizontal sizing value that may depend on the box's intrinsic
/// content contributions.
///
/// `available_width` is the border-box space left after horizontal margins.
/// Returned values are border-box sizes, matching `LayoutInput::known_dimensions`.
fn resolve_intrinsic_width_value(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
    value: Dimension,
    available_width: AvailableSpace,
) -> IntrinsicWidthValue {
    if value.is_stretch() {
        return IntrinsicWidthValue { value: available_width.into_option(), depends_on_block_constraints: false };
    }
    if !value.is_intrinsic() {
        return IntrinsicWidthValue::default();
    }

    if value.is_min_content() {
        let measured = measure_intrinsic_width(tree, node_id, inputs, AvailableSpace::MinContent);
        return IntrinsicWidthValue {
            value: Some(measured.size.width),
            depends_on_block_constraints: measured.depends_on_block_constraints,
        };
    }

    let max_content = measure_intrinsic_width(tree, node_id, inputs, AvailableSpace::MaxContent);
    if value.is_max_content() {
        return IntrinsicWidthValue {
            value: Some(max_content.size.width),
            depends_on_block_constraints: max_content.depends_on_block_constraints,
        };
    }

    let min_content = measure_intrinsic_width(tree, node_id, inputs, AvailableSpace::MinContent);
    IntrinsicWidthValue {
        value: Some(match available_width {
            AvailableSpace::MinContent => min_content.size.width,
            AvailableSpace::MaxContent => max_content.size.width,
            AvailableSpace::Definite(limit) => limit.clamp(min_content.size.width, max_content.size.width),
        }),
        depends_on_block_constraints: min_content.depends_on_block_constraints
            || max_content.depends_on_block_constraints,
    }
}

/// Intrinsic components of the preferred, minimum, and maximum inline sizes.
///
/// Numeric and percentage components are resolved by the formatting-context
/// algorithm that owns their containing block. These fields contain only the
/// values that required intrinsic content measurement (or `stretch`), including
/// their preferred-ratio transfers. They remain candidates until used sizing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IntrinsicWidthConstraints {
    /// Intrinsic component of `width`.
    pub preferred: Option<f32>,
    /// Intrinsic component of `min-width`.
    pub min: Option<f32>,
    /// Intrinsic component of `max-width`.
    pub max: Option<f32>,
    /// Whether any measured contribution changes with the containing block's
    /// block-size.
    pub depends_on_block_constraints: bool,
    /// Whether the preferred width was transferred from the block axis.
    pub applied_aspect_ratio: bool,
}

/// Content-derived constraints for one logical block axis.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct IntrinsicBlockSizeConstraints {
    /// Content-derived preferred block size.
    pub preferred: Option<f32>,
    /// Content-derived minimum block size.
    pub min: Option<f32>,
    /// Content-derived maximum block size.
    pub max: Option<f32>,
    /// Ratio-dependent automatic minimum before the authored maximum caps it.
    automatic_min: Option<f32>,
    /// Whether measuring the contribution observed a block constraint.
    pub depends_on_block_constraints: bool,
}

impl IntrinsicBlockSizeConstraints {
    /// Merge content-derived values with already-resolved authored values.
    #[inline(always)]
    pub(crate) fn resolve_against(self, preferred: Option<f32>, constraint_sources: ResolvedAxisConstraints) -> Self {
        let (min, max) = constraint_sources.resolve(self.min, self.max, self.automatic_min);
        Self {
            preferred: preferred.or(self.preferred),
            min,
            max,
            automatic_min: None,
            depends_on_block_constraints: self.depends_on_block_constraints,
        }
    }
}

/// Authored preferred, minimum, and maximum sizes on a logical block axis.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockSizeProperties {
    /// Authored preferred logical block-size.
    preferred: Dimension,
    /// Authored minimum logical block-size.
    min: Dimension,
    /// Authored maximum logical block-size.
    max: Dimension,
}

impl BlockSizeProperties {
    /// Construct a logical block-axis property triplet.
    #[inline(always)]
    pub(crate) const fn new(preferred: Dimension, min: Dimension, max: Dimension) -> Self {
        Self { preferred, min, max }
    }

    /// Whether a provisional ratio-derived block size must remain content-sized.
    #[inline(always)]
    pub(crate) fn preferred_is_content_based(self, auto_size_is_content_based: bool) -> bool {
        self.preferred.is_intrinsic() || (self.preferred.is_auto() && auto_size_is_content_based)
    }

    #[inline(always)]
    /// Whether any authored block-size property requires intrinsic measurement.
    fn uses_intrinsic_size(self) -> bool {
        self.preferred.is_intrinsic() || self.min.is_intrinsic() || self.max.is_intrinsic()
    }

    #[inline(always)]
    /// Whether aspect-ratio sizing contributes the automatic content minimum.
    fn applies_automatic_minimum(
        self,
        has_preferred_aspect_ratio: bool,
        auto_size_is_content_based: bool,
        is_scroll_container: bool,
    ) -> bool {
        has_preferred_aspect_ratio
            && !is_scroll_container
            && self.min.is_auto()
            && self.preferred_is_content_based(auto_size_is_content_based)
    }

    #[inline(always)]
    /// Resolve authored intrinsic values and the ratio-dependent automatic minimum.
    fn resolve(
        self,
        intrinsic_border_box_size: f32,
        ratio_block_size: Option<f32>,
        auto_size_is_content_based: bool,
        is_scroll_container: bool,
    ) -> IntrinsicBlockSizeConstraints {
        let content_block_size = ratio_block_size.unwrap_or(intrinsic_border_box_size);
        let resolve_explicit = |value: Dimension| value.is_intrinsic().then_some(content_block_size);
        IntrinsicBlockSizeConstraints {
            preferred: resolve_explicit(self.preferred).or_else(|| {
                (self.preferred.is_auto() && auto_size_is_content_based).then_some(ratio_block_size).flatten()
            }),
            min: resolve_explicit(self.min),
            max: resolve_explicit(self.max),
            automatic_min: self
                .applies_automatic_minimum(ratio_block_size.is_some(), auto_size_is_content_based, is_scroll_container)
                .then_some(intrinsic_border_box_size),
            depends_on_block_constraints: false,
        }
    }
}

/// Shared state for resolving a content-based logical block size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContentBasedBlockSize {
    /// Authored logical block-axis properties.
    properties: BlockSizeProperties,
    /// Used preferred ratio, including its sizing-box semantics.
    aspect_ratio: Option<ResolvedAspectRatio>,
    /// Physical padding-and-border sums used for ratio box conversion.
    padding_border: Size<f32>,
    /// Whether an authored automatic block size derives from content here.
    auto_size_is_content_based: bool,
    /// Whether overflow suppresses the ratio-dependent automatic minimum.
    is_scroll_container: bool,
}

impl ContentBasedBlockSize {
    /// Construct the resolver at a formatting-context boundary.
    #[inline(always)]
    pub(crate) const fn new(
        properties: BlockSizeProperties,
        aspect_ratio: Option<ResolvedAspectRatio>,
        padding_border: Size<f32>,
        auto_size_is_content_based: bool,
        is_scroll_container: bool,
    ) -> Self {
        Self { properties, aspect_ratio, padding_border, auto_size_is_content_based, is_scroll_container }
    }

    /// Whether the real intrinsic block contribution is required.
    #[inline(always)]
    pub(crate) fn requires_intrinsic_measurement(self) -> bool {
        self.properties.uses_intrinsic_size()
            || self.properties.applies_automatic_minimum(
                self.aspect_ratio.is_some(),
                self.auto_size_is_content_based,
                self.is_scroll_container,
            )
    }

    /// Resolve the content-derived block-axis constraints.
    #[inline(always)]
    pub(crate) fn resolve(
        self,
        writing_mode: WritingMode,
        outer_inline_size: Option<f32>,
        intrinsic_border_box_size: f32,
    ) -> IntrinsicBlockSizeConstraints {
        let physical_size = writing_mode.to_physical(LogicalSize { inline_size: outer_inline_size, block_size: None });
        let ratio_size = physical_size.maybe_apply_aspect_ratio_with_box_sizing(
            self.aspect_ratio,
            BoxSizing::BorderBox,
            self.padding_border,
        );
        let ratio_block_size = writing_mode.to_logical(ratio_size).block_size;
        self.properties.resolve(
            intrinsic_border_box_size,
            ratio_block_size,
            self.auto_size_is_content_based,
            self.is_scroll_container,
        )
    }
}

/// Measure a node's real intrinsic block contribution after its inline size is known.
pub(crate) fn measure_content_based_block_size(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    mut child_input: ChildLayoutInput,
    resolver: ContentBasedBlockSize,
) -> IntrinsicBlockSizeConstraints {
    if !resolver.requires_intrinsic_measurement() {
        return IntrinsicBlockSizeConstraints::default();
    }

    let writing_mode = tree.get_writing_mode(node_id);
    let mut known_logical_size = writing_mode.to_logical(child_input.known_dimensions);
    let outer_inline_size = known_logical_size.inline_size;
    known_logical_size.block_size = None;
    child_input.known_dimensions = writing_mode.to_physical(known_logical_size);
    child_input.sizing_mode = SizingMode::ContentSize;
    let mut probe = child_input.into_measurement(RequestedAxis::from(writing_mode.block_axis()));
    probe.sizing_purpose = crate::SizingPurpose::ContentProbe;
    let measured = tree.compute_child_size(node_id, probe);
    let mut constraints =
        resolver.resolve(writing_mode, outer_inline_size, writing_mode.to_logical(measured.size).block_size);
    constraints.depends_on_block_constraints = measured.depends_on_block_constraints;
    constraints
}

/// Resolve all three horizontal intrinsic sizing properties at one ownership
/// seam.
///
/// Keeping the triplet together prevents block, flex, and grid from drifting
/// into subtly different preferred/min/max ordering. Repeated content probes
/// remain pass-local and are deduplicated by Taffy's layout cache.
pub(crate) fn resolve_intrinsic_width_constraints(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
    preferred: Dimension,
    min: Dimension,
    max: Dimension,
    available_width: AvailableSpace,
) -> IntrinsicWidthConstraints {
    let preferred = resolve_intrinsic_width_value(tree, node_id, inputs, preferred, available_width);
    let min = resolve_intrinsic_width_value(tree, node_id, inputs, min, available_width);
    let max = resolve_intrinsic_width_value(tree, node_id, inputs, max, available_width);
    IntrinsicWidthConstraints {
        preferred: preferred.value,
        min: min.value,
        max: max.value,
        depends_on_block_constraints: preferred.depends_on_block_constraints
            || min.depends_on_block_constraints
            || max.depends_on_block_constraints,
        applied_aspect_ratio: false,
    }
}

/// Compatibility name for the result of shared used-width resolution.
pub type ResolvedIntrinsicWidthInputs = super::used_size::ResolvedWidthInputs;

/// Compatibility entry point retaining intrinsic measurement provenance.
pub fn resolve_intrinsic_width_inputs_with_provenance(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
) -> ResolvedIntrinsicWidthInputs {
    super::used_size::resolve_used_width_inputs(tree, node_id, inputs)
}

/// Measure preferred/minimum/maximum width candidates without assigning a
/// final width or clamping raw content contributions to authored limits.
///
/// All values are border-box sizes. Numeric and percentage constraints remain
/// the responsibility of the shared used-size stage. Recursive content probes
/// use `ContentSize`, keeping the original intrinsic contribution available.
pub fn measure_intrinsic_width_constraints(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
) -> IntrinsicWidthConstraints {
    if inputs.sizing_mode != SizingMode::InherentSize {
        return IntrinsicWidthConstraints::default();
    }

    let percentage_basis = inputs.constraint_space(tree.get_writing_mode(node_id)).margin_padding_percentage_basis();
    let (
        raw_size,
        raw_min_size,
        raw_max_size,
        margin,
        transferred_preferred_width,
        transferred_min_width,
        transferred_max_width,
    ) = {
        let aspect_ratio = tree.get_resolved_aspect_ratio(node_id);
        let style = tree.get_core_container_style(node_id);
        let raw_size = style.size();
        let raw_min_size = style.min_size().map(crate::Dimension::from);
        let raw_max_size = style.max_size().map(crate::Dimension::from);
        let margin = style.margin().resolve_or_zero(percentage_basis, |value, basis| tree.calc(value, basis));
        let padding = style.padding().resolve_or_zero(percentage_basis, |value, basis| tree.calc(value, basis));
        let border = style.border().resolve_or_zero(percentage_basis, |value, basis| tree.calc(value, basis));
        let box_sizing_adjustment =
            if style.box_sizing() == BoxSizing::ContentBox { (padding + border).sum_axes() } else { Size::ZERO };
        let padding_border_size = (padding + border).sum_axes();
        let box_sizing = style.box_sizing();
        let transferred_width = |raw: Size<Dimension>| {
            raw.maybe_resolve(inputs.parent_size, |value, basis| tree.calc(value, basis))
                .maybe_apply_aspect_ratio_with_box_sizing(aspect_ratio, box_sizing, padding_border_size)
                .maybe_add(box_sizing_adjustment)
                .width
        };
        (
            raw_size,
            raw_min_size,
            raw_max_size,
            margin,
            raw_size.width.is_intrinsic().then(|| transferred_width(raw_size)).flatten(),
            raw_min_size.width.is_intrinsic().then(|| transferred_width(raw_min_size)).flatten(),
            raw_max_size.width.is_intrinsic().then(|| transferred_width(raw_max_size)).flatten(),
        )
    };
    let available_width = inputs.available_space.width.maybe_sub(margin.horizontal_axis_sum());

    let intrinsic = resolve_intrinsic_width_constraints(
        tree,
        node_id,
        inputs,
        raw_size.width,
        raw_min_size.width,
        raw_max_size.width,
        available_width,
    );
    let applied_aspect_ratio = inputs.known_dimensions.width.is_none() && transferred_preferred_width.is_some();
    let preferred = transferred_preferred_width.or(intrinsic.preferred);
    let min_size = transferred_min_width.or(intrinsic.min);
    let max_size = transferred_max_width.or(intrinsic.max);

    IntrinsicWidthConstraints {
        preferred,
        min: min_size,
        max: max_size,
        depends_on_block_constraints: intrinsic.depends_on_block_constraints,
        applied_aspect_ratio,
    }
}
