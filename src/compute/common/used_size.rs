//! Shared resolution of final border-box sizes at layout-algorithm boundaries.

use super::aspect_ratio::{
    resolve_size_constraints, ResolvedSizeConstraints, SizeConstraintInput, TransferredSizesMode,
};
use super::intrinsic_size::{
    measure_content_based_block_size, measure_intrinsic_width_constraints, BlockSizeProperties, ContentBasedBlockSize,
};
use crate::tree::{ChildLayoutInput, LayoutPartialTreeExt, RequestedAxis};
use crate::{
    AvailableSpace, BoxSizing, CoreStyle, LayoutInput, LayoutPartialTree, LogicalSize, MaybeMath, MaybeResolve,
    ResolveOrZero, RunMode, Size, SizingMode,
};

/// A final used-width input together with its intrinsic measurement provenance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedWidthInputs {
    /// Input whose synthesized width has passed all applicable constraints.
    /// Parent-supplied fixed dimensions are preserved.
    pub inputs: LayoutInput,
    /// Whether measuring intrinsic contributions observed block constraints.
    pub depends_on_block_constraints: bool,
    /// Whether the preferred aspect ratio supplied the synthesized width.
    pub applied_aspect_ratio: bool,
}

/// Resolve a content-derived preferred width at the shared used-size boundary.
///
/// Measurement supplies candidates, while this stage resolves authored numeric
/// and percentage constraints using the containing block, merges both kinds of
/// limits, and only then assigns a final `known_dimensions.width`. All layout
/// algorithms and browser integrations use the same ordering.
pub fn resolve_used_width_inputs(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
) -> ResolvedWidthInputs {
    resolve_used_width_inputs_with_auto_width(tree, node_id, inputs, None)
}

/// Preserve an automatic width selected by the owning formatting context,
/// while still applying authored intrinsic bounds before it becomes fixed.
pub(crate) fn resolve_used_width_inputs_with_auto_width(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    mut inputs: LayoutInput,
    auto_width: Option<f32>,
) -> ResolvedWidthInputs {
    if inputs.sizing_mode != SizingMode::InherentSize || inputs.known_dimensions.width.is_some() {
        return ResolvedWidthInputs { inputs, depends_on_block_constraints: false, applied_aspect_ratio: false };
    }

    let style = tree.get_core_container_style(node_id);
    let min = style.min_size().width;
    let max = style.max_size().width;
    let preferred = style.size().width;
    let has_constrained_intrinsic_preferred = preferred.is_intrinsic() && (!min.is_auto() || !max.is_auto());
    let has_intrinsic_bounds = preferred.is_stretch()
        || has_constrained_intrinsic_preferred
        || min.is_intrinsic()
        || min.is_stretch()
        || max.is_intrinsic()
        || max.is_stretch();
    drop(style);
    // Unconstrained preferred keywords remain owned by the upstream algorithms.
    // Resolve constrained keywords before an orthogonal contribution is measured,
    // so its wrapping height reflects the used width rather than max-content.
    if !has_intrinsic_bounds {
        return ResolvedWidthInputs { inputs, depends_on_block_constraints: false, applied_aspect_ratio: false };
    }
    let intrinsic = measure_intrinsic_width_constraints(tree, node_id, inputs);
    if intrinsic.preferred.is_none() && intrinsic.min.is_none() && intrinsic.max.is_none() {
        return ResolvedWidthInputs {
            inputs,
            depends_on_block_constraints: intrinsic.depends_on_block_constraints,
            applied_aspect_ratio: intrinsic.applied_aspect_ratio,
        };
    }

    let (resolved, padding_border) = resolve_authored_size_constraints(tree, node_id, inputs);
    let resolved = resolved.with_intrinsic_width(intrinsic);

    // An auto preferred size still needs its intrinsic min/max constraints.
    // Measure the unconstrained auto size first; treating an intrinsic minimum
    // itself as the preferred size would prevent the box from growing.
    let mut depends_on_block_constraints = intrinsic.depends_on_block_constraints;
    let preferred = resolved.size.width.or(auto_width).or_else(|| {
        let measured = tree.measure_child_size_with_metadata(
            node_id,
            ChildLayoutInput::new(
                inputs.known_dimensions,
                inputs.parent_size,
                inputs.parent_writing_mode,
                inputs.available_space,
                SizingMode::ContentSize,
                inputs.vertical_margins_are_collapsible,
            )
            .with_block_auto_behavior(inputs.block_auto_behavior),
            RequestedAxis::Horizontal,
        );
        depends_on_block_constraints |= measured.depends_on_block_constraints;
        Some(measured.size.width)
    });

    inputs.known_dimensions.width =
        resolve_used_axis(None, preferred, resolved.min_size.width, resolved.max_size.width, padding_border.width);
    ResolvedWidthInputs {
        inputs,
        depends_on_block_constraints,
        applied_aspect_ratio: resolved.aspect_ratio_applied.width,
    }
}

/// Resolve the automatic block size of a non-replaced flow box with a
/// preferred ratio. The formatting context provides its inline constraints;
/// the same content probe and minimum rules as block layout supply its height.
pub fn resolve_ratio_block_inputs(
    tree: &mut impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
) -> LayoutInput {
    let writing_mode = tree.get_writing_mode(node_id);
    if inputs.sizing_mode != SizingMode::InherentSize
        || inputs.run_mode == RunMode::PerformHiddenLayout
        || inputs.axis == RequestedAxis::from(writing_mode.inline_axis())
        || writing_mode.to_logical(inputs.known_dimensions).block_size.is_some()
    {
        return inputs;
    }
    let aspect_ratio = tree.get_resolved_aspect_ratio(node_id);
    let auto_is_content_based = inputs.block_auto_behavior.is_content_based(aspect_ratio.is_some());
    if aspect_ratio.is_none() || !auto_is_content_based {
        return inputs;
    }
    let style = tree.get_core_container_style(node_id);
    let preferred = writing_mode.to_logical(style.size()).block_size;
    let min = writing_mode.to_logical(style.min_size()).block_size;
    let max = writing_mode.to_logical(style.max_size()).block_size;
    let overflow = style.overflow();
    if !preferred.is_auto() || !min.is_auto() || overflow.x.is_scroll_container() || overflow.y.is_scroll_container() {
        return inputs;
    }
    drop(style);

    let mut inputs = resolve_used_width_inputs(tree, node_id, inputs).inputs;
    let known = writing_mode.to_logical(inputs.known_dimensions);
    if known.block_size.is_some() {
        return inputs;
    }
    let (constraints, padding_border) = resolve_authored_size_constraints(tree, node_id, inputs);
    let min_size = writing_mode.to_logical(constraints.min_size);
    let max_size = writing_mode.to_logical(constraints.max_size);
    let padding_border_size = writing_mode.to_logical(padding_border);
    let style_size = writing_mode.to_logical(constraints.size);
    let Some(inline_size) = resolve_used_axis(
        known.inline_size,
        style_size.inline_size,
        min_size.inline_size,
        max_size.inline_size,
        padding_border_size.inline_size,
    ) else {
        return inputs;
    };
    let resolver = ContentBasedBlockSize::new(
        BlockSizeProperties::new(preferred, min.into(), max.into()),
        aspect_ratio,
        padding_border,
        auto_is_content_based,
        false,
    );
    let measured = measure_content_based_block_size(
        tree,
        node_id,
        ChildLayoutInput::new(
            writing_mode.to_physical(LogicalSize { inline_size: Some(inline_size), block_size: None }),
            inputs.parent_size,
            inputs.parent_writing_mode,
            writing_mode.to_physical(LogicalSize {
                inline_size: AvailableSpace::Definite(inline_size),
                block_size: AvailableSpace::MaxContent,
            }),
            SizingMode::ContentSize,
            inputs.vertical_margins_are_collapsible,
        )
        .with_block_auto_behavior(inputs.block_auto_behavior),
        resolver,
    )
    .resolve_against(None, constraints.block_axis_constraints(writing_mode));
    let block_size =
        resolve_used_axis(None, measured.preferred, measured.min, measured.max, padding_border_size.block_size);
    inputs.known_dimensions = writing_mode.to_physical(LogicalSize { inline_size: Some(inline_size), block_size });
    inputs
}

fn resolve_authored_size_constraints(
    tree: &impl LayoutPartialTree,
    node_id: crate::NodeId,
    inputs: LayoutInput,
) -> (ResolvedSizeConstraints, Size<f32>) {
    let writing_mode = tree.get_writing_mode(node_id);
    let percentage_basis = inputs.constraint_space(writing_mode).margin_padding_percentage_basis();
    let aspect_ratio = tree.get_resolved_aspect_ratio(node_id);
    let style = tree.get_core_container_style(node_id);
    let calc = |value, basis| tree.calc(value, basis);
    let padding = style.padding().resolve_or_zero(percentage_basis, calc);
    let border = style.border().resolve_or_zero(percentage_basis, calc);
    let padding_border = (padding + border).sum_axes();
    let adjustment = if style.box_sizing() == BoxSizing::ContentBox { padding_border } else { Size::ZERO };
    let raw_size = style.size();
    let resolved = resolve_size_constraints(SizeConstraintInput {
        size: raw_size.maybe_resolve(inputs.parent_size, calc).maybe_add(adjustment),
        min_size: style.min_size().maybe_resolve(inputs.parent_size, calc).maybe_add(adjustment),
        max_size: style.max_size().maybe_resolve(inputs.parent_size, calc).maybe_add(adjustment),
        size_is_auto: raw_size.map(|value| value.is_auto()),
        writing_mode,
        block_auto_behavior: inputs.block_auto_behavior,
        transferred_sizes_mode: TransferredSizesMode::Normal,
        aspect_ratio,
        padding_border,
    });
    (resolved, padding_border)
}

/// Resolve one used border-box axis while preserving a fixed size supplied by
/// the parent formatting context.
///
/// A known dimension is already the result of the parent's sizing algorithm,
/// so the child must not apply its style min/max constraints again. The
/// padding-border floor remains an unconditional border-box invariant.
#[inline(always)]
pub(crate) fn resolve_used_axis(
    known_dimension: Option<f32>,
    synthesized_size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    minimum_border_box_size: f32,
) -> Option<f32> {
    known_dimension
        .map(|size| size.max(minimum_border_box_size))
        .or_else(|| synthesized_size.map(|size| size.maybe_clamp(min_size, max_size).max(minimum_border_box_size)))
}

/// Resolve synthesized preferred sizes without re-clamping dimensions that a
/// parent formatting context has already fixed.
///
/// `LayoutInput::known_dimensions` is an exact used border-box size, not a
/// style suggestion. Min/max constraints apply only to axes still synthesized
/// by the child algorithm; the structural padding/border floor applies to both.
#[inline(always)]
pub(crate) fn resolve_used_size(
    known_dimensions: Size<Option<f32>>,
    synthesized_size: Size<Option<f32>>,
    min_size: Size<Option<f32>>,
    max_size: Size<Option<f32>>,
    minimum_border_box_size: Size<f32>,
) -> Size<Option<f32>> {
    Size {
        width: resolve_used_axis(
            known_dimensions.width,
            synthesized_size.width,
            min_size.width,
            max_size.width,
            minimum_border_box_size.width,
        ),
        height: resolve_used_axis(
            known_dimensions.height,
            synthesized_size.height,
            min_size.height,
            max_size.height,
            minimum_border_box_size.height,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_used_axis_is_not_reclamped_by_child_constraints() {
        assert_eq!(resolve_used_axis(Some(100.0), Some(50.0), None, Some(50.0), 20.0), Some(100.0));
        assert_eq!(resolve_used_axis(None, Some(100.0), None, Some(50.0), 20.0), Some(50.0));
    }

    #[test]
    fn padding_and_border_floor_known_used_axis() {
        assert_eq!(resolve_used_axis(Some(12.0), None, None, Some(10.0), 22.0), Some(22.0));
    }
}
