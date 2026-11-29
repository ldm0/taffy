use taffy::prelude::*;
use taffy::{
    compute_block_layout, compute_flexbox_layout, compute_grid_layout, compute_leaf_layout_with_context,
    compute_root_layout, IntrinsicSizeResult, LayoutBlockContainer, LayoutFlexboxContainer, LayoutGridContainer,
    LayoutInput, LayoutOutput, LeafLayoutContext, RequestedAxis, ResolvedAspectRatio, RunMode,
};

#[derive(Clone)]
pub(super) struct TestNode {
    pub(super) style: Style,
    pub(super) scrollbar_insets: Rect<f32>,
    pub(super) resolved_aspect_ratio: Option<ResolvedAspectRatio>,
    pub(super) indefinite_block_percentage_basis: bool,
    pub(super) align_floats: bool,
    pub(super) children: Vec<usize>,
    leaf: bool,
    measured_size: Size<f32>,
    layout: Layout,
    hoisted_children: Vec<NodeId>,
}

impl TestNode {
    pub(super) fn container(display: Display, style: Style, scrollbar_insets: Rect<f32>) -> Self {
        Self {
            style: Style { display, ..style },
            scrollbar_insets,
            resolved_aspect_ratio: None,
            indefinite_block_percentage_basis: false,
            align_floats: false,
            children: Vec::new(),
            leaf: false,
            measured_size: Size::ZERO,
            layout: Layout::with_order(0),
            hoisted_children: Vec::new(),
        }
    }

    pub(super) fn leaf(style: Style, measured_size: Size<f32>) -> Self {
        Self {
            style,
            scrollbar_insets: Rect::ZERO,
            resolved_aspect_ratio: None,
            indefinite_block_percentage_basis: false,
            align_floats: false,
            children: Vec::new(),
            leaf: true,
            measured_size,
            layout: Layout::with_order(0),
            hoisted_children: Vec::new(),
        }
    }
}

pub(super) struct TestTree {
    pub(super) nodes: Vec<TestNode>,
    size_probes: Vec<(NodeId, LayoutInput)>,
}

impl TestTree {
    pub(super) fn new(root: TestNode, child: TestNode) -> Self {
        let mut nodes = vec![root, child];
        nodes[0].children.push(1);
        Self { nodes, size_probes: Vec::new() }
    }

    pub(super) fn compute(&mut self, available_space: Size<AvailableSpace>) {
        compute_root_layout(self, NodeId::from(0_usize), available_space);
    }

    pub(super) fn layout(&self, index: usize) -> Layout {
        self.nodes[index].layout
    }
}

pub(super) struct ChildIter<'a>(std::slice::Iter<'a, usize>);

impl Iterator for ChildIter<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().copied().map(NodeId::from)
    }
}

impl TraversePartialTree for TestTree {
    type ChildIter<'a> = ChildIter<'a>;

    fn child_ids(&self, parent_node_id: NodeId) -> Self::ChildIter<'_> {
        ChildIter(self.nodes[usize::from(parent_node_id)].children.iter())
    }

    fn child_count(&self, parent_node_id: NodeId) -> usize {
        self.nodes[usize::from(parent_node_id)].children.len()
    }

    fn get_child_id(&self, parent_node_id: NodeId, child_index: usize) -> NodeId {
        NodeId::from(self.nodes[usize::from(parent_node_id)].children[child_index])
    }
}

impl LayoutPartialTree for TestTree {
    type CustomIdent = String;
    type CoreContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        &self.nodes[usize::from(node_id)].style
    }

    fn get_scrollbar_insets(&self, node_id: NodeId) -> Rect<f32> {
        self.nodes[usize::from(node_id)].scrollbar_insets
    }

    fn get_resolved_aspect_ratio(&self, node_id: NodeId) -> Option<ResolvedAspectRatio> {
        let node = &self.nodes[usize::from(node_id)];
        node.resolved_aspect_ratio.or_else(|| {
            node.style.aspect_ratio.and_then(|ratio| ResolvedAspectRatio::new(ratio, node.style.box_sizing))
        })
    }

    fn set_unrounded_layout(&mut self, node_id: NodeId, layout: &Layout) {
        self.nodes[usize::from(node_id)].layout = *layout;
    }

    fn compute_child_layout(&mut self, node_id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        let index = usize::from(node_id);
        let context = LeafLayoutContext::new(
            self.get_writing_mode(node_id),
            self.get_resolved_aspect_ratio(node_id),
            self.nodes[index].scrollbar_insets,
        );
        let style = self.nodes[index].style.clone();
        if self.nodes[index].leaf {
            let measured_size = self.nodes[index].measured_size;
            return compute_leaf_layout_with_context(
                inputs,
                &style,
                context,
                |_value, _basis| 0.0,
                |known, _available| Size {
                    width: known.width.unwrap_or(measured_size.width),
                    height: known.height.unwrap_or(measured_size.height),
                },
            );
        }

        let mut result = match style.display {
            Display::Block | Display::FlowRoot => compute_block_layout(self, node_id, inputs, None),
            Display::Flex => compute_flexbox_layout(self, node_id, inputs),
            Display::Grid => compute_grid_layout(self, node_id, inputs),
            Display::None => unreachable!("hidden layout is not needed by these tests"),
        };
        if inputs.run_mode == taffy::RunMode::PerformLayout {
            taffy::compute_oof_layout(self, node_id, &mut result);
        }
        result
    }

    fn compute_child_size(&mut self, node_id: NodeId, inputs: LayoutInput) -> IntrinsicSizeResult {
        self.size_probes.push((node_id, inputs));
        self.compute_child_layout(node_id, inputs).into_intrinsic_size_result()
    }
}

impl LayoutBlockContainer for TestTree {
    type BlockContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type BlockItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_block_container_style(&self, node_id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_block_child_style(&self, child_node_id: NodeId) -> Self::BlockItemStyle<'_> {
        self.get_core_container_style(child_node_id)
    }

    fn get_block_percentage_resolution_height(&self, node_id: NodeId, height: Option<f32>) -> Option<f32> {
        if self.nodes[usize::from(node_id)].indefinite_block_percentage_basis {
            None
        } else {
            height
        }
    }

    #[cfg(feature = "float_layout")]
    fn block_alignment_includes_floats(&self, node_id: NodeId) -> bool {
        self.nodes[usize::from(node_id)].align_floats
    }
}

impl LayoutFlexboxContainer for TestTree {
    type FlexboxContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_flexbox_container_style(&self, node_id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_flexbox_child_style(&self, child_node_id: NodeId) -> Self::FlexboxItemStyle<'_> {
        self.get_core_container_style(child_node_id)
    }
}

impl LayoutGridContainer for TestTree {
    type GridContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type GridItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        self.get_core_container_style(child_node_id)
    }
}

impl taffy::CacheTree for TestTree {
    fn cache_get(&mut self, _: NodeId, _: &LayoutInput) -> Option<LayoutOutput> {
        None
    }
    fn cache_store(&mut self, _: NodeId, _: &LayoutInput, _: LayoutOutput) {}
    fn cache_clear(&mut self, _: NodeId) {}
}
impl taffy::LayoutContainingBlock for TestTree {
    type OofItemStyle<'a>
        = &'a Style
    where
        Self: 'a;
    fn get_oof_item_style(&self, id: NodeId) -> &Style {
        &self.nodes[usize::from(id)].style
    }
    fn clear_hoisted_children(&mut self, id: NodeId) {
        self.nodes[usize::from(id)].hoisted_children.clear();
    }
    fn add_hoisted_children(&mut self, id: NodeId, children: &[NodeId]) {
        self.nodes[usize::from(id)].hoisted_children.extend_from_slice(children);
    }
}

#[test]
fn pure_size_probes_use_compute_child_size() {
    let root = TestNode::container(
        Display::Flex,
        Style {
            position: Position::Relative,
            size: Size { width: Dimension::min_content(), height: auto() },
            ..Style::default()
        },
        Rect::ZERO,
    );
    let mut tree = TestTree::new(root, TestNode::leaf(Style::default(), Size { width: 30.0, height: 10.0 }));
    let absolute =
        TestNode::leaf(Style { position: Position::Absolute, ..Style::default() }, Size { width: 20.0, height: 15.0 });
    tree.nodes[0].children.push(2);
    tree.nodes.push(absolute);
    tree.compute(Size { width: AvailableSpace::Definite(120.0), height: AvailableSpace::Definite(80.0) });

    for (node, axis, width) in [
        (0_usize, RequestedAxis::Both, AvailableSpace::MinContent),
        (1, RequestedAxis::Horizontal, AvailableSpace::MinContent),
        (1, RequestedAxis::Vertical, AvailableSpace::Definite(30.0)),
        (2, RequestedAxis::Horizontal, AvailableSpace::MinContent),
        (2, RequestedAxis::Horizontal, AvailableSpace::MaxContent),
        (2, RequestedAxis::Both, AvailableSpace::Definite(30.0)),
    ] {
        assert!(
            tree.size_probes.iter().any(|(id, inputs)| *id == NodeId::from(node)
                && inputs.run_mode == RunMode::ComputeSize
                && inputs.axis == axis
                && inputs.available_space.width == width),
            "missing size probe for node {node} on {axis:?} at {width:?}"
        );
    }
}
