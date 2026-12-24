//! Default dashboard view: global forwarding and proxy relationships.
//!
//! The view is deliberately profile-agnostic: it gathers every open flow from
//! active profiles, deduplicates jump hosts, and draws each flow as a colored
//! line whose dash pattern encodes the protocol.

use std::collections::{HashMap, HashSet};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};
use omni_tunnel_app::{AppState, EndpointSide, FlowInfo, FlowProtocol, HostInfo, ProfileState};

#[derive(Clone, Copy)]
struct Palette {
    bg: Color32,
    panel_border: Color32,
    card: Color32,
    card_border: Color32,
    text: Color32,
    sub: Color32,
    muted: Color32,
    teal: Color32,
    ring: Color32,
    pill_fill: Color32,
    pill_border: Color32,
    egress_fill: Color32,
    egress_border: Color32,
    target_dot: Color32,
    jump_badge: Color32,
    legend_neutral: Color32,
    flows: [Color32; 10],
}

impl Palette {
    fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(13, 17, 23),
            panel_border: Color32::from_rgb(31, 42, 53),
            card: Color32::from_rgb(17, 26, 35),
            card_border: Color32::from_rgb(34, 48, 61),
            text: Color32::from_rgb(230, 237, 243),
            sub: Color32::from_rgb(139, 152, 165),
            muted: Color32::from_rgb(125, 137, 150),
            teal: Color32::from_rgb(42, 154, 162),
            ring: Color32::from_rgb(143, 227, 232),
            pill_fill: Color32::from_rgb(16, 25, 34),
            pill_border: Color32::from_rgb(43, 57, 72),
            egress_fill: Color32::from_rgb(27, 31, 36),
            egress_border: Color32::from_rgb(58, 69, 80),
            target_dot: Color32::from_rgb(247, 120, 186),
            jump_badge: Color32::from_rgb(23, 52, 58),
            legend_neutral: Color32::from_rgb(201, 209, 217),
            flows: [
                Color32::from_rgb(88, 166, 255),
                Color32::from_rgb(240, 136, 62),
                Color32::from_rgb(188, 140, 255),
                Color32::from_rgb(63, 185, 80),
                Color32::from_rgb(247, 120, 186),
                Color32::from_rgb(210, 153, 34),
                Color32::from_rgb(57, 197, 207),
                Color32::from_rgb(255, 123, 114),
                Color32::from_rgb(163, 113, 247),
                Color32::from_rgb(126, 231, 135),
            ],
        }
    }

    fn light() -> Self {
        Self {
            bg: Color32::from_rgb(255, 255, 255),
            panel_border: Color32::from_rgb(208, 215, 222),
            card: Color32::from_rgb(246, 248, 250),
            card_border: Color32::from_rgb(208, 215, 222),
            text: Color32::from_rgb(31, 35, 40),
            sub: Color32::from_rgb(87, 96, 106),
            muted: Color32::from_rgb(110, 119, 129),
            teal: Color32::from_rgb(27, 127, 136),
            ring: Color32::from_rgb(27, 127, 136),
            pill_fill: Color32::from_rgb(255, 255, 255),
            pill_border: Color32::from_rgb(208, 215, 222),
            egress_fill: Color32::from_rgb(246, 248, 250),
            egress_border: Color32::from_rgb(175, 184, 193),
            target_dot: Color32::from_rgb(191, 57, 137),
            jump_badge: Color32::from_rgb(216, 240, 242),
            legend_neutral: Color32::from_rgb(87, 96, 106),
            flows: [
                Color32::from_rgb(9, 105, 218),
                Color32::from_rgb(188, 76, 0),
                Color32::from_rgb(130, 80, 223),
                Color32::from_rgb(26, 127, 55),
                Color32::from_rgb(191, 57, 137),
                Color32::from_rgb(154, 103, 0),
                Color32::from_rgb(8, 145, 178),
                Color32::from_rgb(207, 34, 46),
                Color32::from_rgb(102, 57, 186),
                Color32::from_rgb(45, 164, 78),
            ],
        }
    }

    fn for_current_theme(ui: &egui::Ui) -> Self {
        if ui.visuals().dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

const HEADER_H: f32 = 42.0;
const CARD_PAD: f32 = 12.0;
const SECTION_H: f32 = 18.0;
const ROW_H: f32 = 24.0;
const ROW_GAP: f32 = 6.0;
const OUTSIDE_GAP: f32 = 10.0;
const CARD_GAP: f32 = 16.0;
const LEGEND_H: f32 = 58.0;
const TOP_MARGIN: f32 = 8.0;
const HEADER_ROW_H: f32 = 24.0;
const JUMP_ROW_H: f32 = 22.0;

#[derive(Clone, Debug)]
struct EndpointItem {
    key: String,
    label: String,
    egress: bool,
}

#[derive(Clone)]
struct TargetGroup {
    target: HostInfo,
    exits_inside: Vec<EndpointItem>,
    listeners: Vec<EndpointItem>,
    exits_outside: Vec<EndpointItem>,
}

struct EndpointLayout {
    endpoint: EndpointItem,
    rect: Rect,
}

struct SectionLayout {
    title: &'static str,
    title_pos: Pos2,
    endpoints: Vec<EndpointLayout>,
}

struct CardLayout {
    rect: Rect,
    title: String,
    sections: Vec<SectionLayout>,
    outside: Vec<EndpointLayout>,
}

struct JumpLayout {
    host: HostInfo,
    index: usize,
    pos: Pos2,
}

pub(crate) fn summary(state: &AppState) -> (usize, usize) {
    let flows = gather_flows(state);
    let mut jumps = HashSet::new();
    for flow in &flows {
        for hop in &flow.jumps {
            jumps.insert(hop.clone());
        }
    }
    (jumps.len(), flows.len())
}

pub(crate) fn show(ui: &mut egui::Ui, state: &AppState) {
    let theme = Palette::for_current_theme(ui);
    let flows = gather_flows(state);
    if flows.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label("No active forwarding or proxy flows.");
        });
        return;
    }

    let mut local_listeners = Vec::new();
    let mut local_exits_inside = Vec::new();
    let mut local_exits_outside = Vec::new();
    let mut targets: Vec<TargetGroup> = Vec::new();
    let mut target_index: HashMap<String, usize> = HashMap::new();

    let get_target = |target: &HostInfo,
                      targets: &mut Vec<TargetGroup>,
                      target_index: &mut HashMap<String, usize>|
     -> usize {
        let key = target.label();
        if let Some(index) = target_index.get(&key) {
            return *index;
        }
        let index = targets.len();
        targets.push(TargetGroup {
            target: target.clone(),
            exits_inside: Vec::new(),
            listeners: Vec::new(),
            exits_outside: Vec::new(),
        });
        target_index.insert(key, index);
        index
    };

    for flow in &flows {
        let listener = EndpointItem {
            key: listener_key(flow),
            label: flow.listener_label.clone(),
            egress: false,
        };
        let exit = EndpointItem {
            key: exit_key(flow),
            label: flow.exit_label.clone(),
            egress: flow.exit_is_egress,
        };
        match flow.listener_side {
            EndpointSide::Local => push_unique(&mut local_listeners, listener),
            EndpointSide::Target => {
                let index = get_target(&flow.target, &mut targets, &mut target_index);
                push_unique(&mut targets[index].listeners, listener);
            }
        }
        match flow.exit_side {
            EndpointSide::Local => {
                if flow.exit_is_egress || !flow.exit_inside {
                    push_unique(&mut local_exits_outside, exit);
                } else {
                    push_unique(&mut local_exits_inside, exit);
                }
            }
            EndpointSide::Target => {
                let index = get_target(&flow.target, &mut targets, &mut target_index);
                if flow.exit_is_egress || !flow.exit_inside {
                    push_unique(&mut targets[index].exits_outside, exit);
                } else {
                    push_unique(&mut targets[index].exits_inside, exit);
                }
            }
        }
    }

    // Collect jump hosts and their level from the local side.
    let mut jumps: Vec<HostInfo> = Vec::new();
    let mut jump_levels: HashMap<HostInfo, usize> = HashMap::new();
    for flow in &flows {
        for (idx, hop) in flow.jumps.iter().enumerate() {
            if !jumps.contains(hop) {
                jumps.push(hop.clone());
            }
            let level = if flow.listener_side == EndpointSide::Local {
                idx
            } else {
                flow.jumps.len().saturating_sub(1).saturating_sub(idx)
            };
            jump_levels
                .entry(hop.clone())
                .and_modify(|existing| *existing = (*existing).min(level))
                .or_insert(level);
        }
    }

    let left_out_w = local_exits_outside
        .iter()
        .map(|endpoint| endpoint_width(endpoint))
        .fold(0.0_f32, f32::max);
    let right_out_w = targets
        .iter()
        .flat_map(|target| target.exits_outside.iter())
        .map(endpoint_width)
        .fold(0.0_f32, f32::max);

    let left_card_w = 250.0;
    let target_card_w = 270.0;
    let left_card_natural = card_height(
        &[
            ("LISTENERS", local_listeners.len()),
            ("EXITS", local_exits_inside.len()),
        ],
        local_exits_outside.len(),
    );
    let target_natural: Vec<f32> = targets
        .iter()
        .map(|target| {
            card_height(
                &[
                    ("EXITS", target.exits_inside.len()),
                    ("LISTENERS", target.listeners.len()),
                ],
                target.exits_outside.len(),
            )
        })
        .collect();
    let target_total: f32 =
        target_natural.iter().sum::<f32>() + CARD_GAP * targets.len().saturating_sub(1) as f32;
    let local_card_h = left_card_natural.max(target_total);

    let jump_legend_h = if jumps.is_empty() {
        0.0
    } else {
        jumps.len() as f32 * JUMP_ROW_H + 8.0
    };
    let min_middle = 280.0;
    let gap = 10.0;
    let min_width = 12.0 * 2.0
        + left_out_w
        + if left_out_w > 0.0 { gap } else { 0.0 }
        + left_card_w
        + gap * 2.0
        + min_middle
        + gap * 2.0
        + target_card_w
        + if right_out_w > 0.0 { gap } else { 0.0 }
        + right_out_w;

    let available_w = ui.available_width();
    let available_h = ui.available_height();
    let canvas_w = available_w.max(min_width);
    let diagram_h = local_card_h.max(target_total).max(220.0);
    let base_h = TOP_MARGIN + HEADER_ROW_H + jump_legend_h + diagram_h + LEGEND_H + TOP_MARGIN;
    let canvas_h = base_h.max(available_h);
    let diagram_h = canvas_h - (TOP_MARGIN + HEADER_ROW_H + jump_legend_h + LEGEND_H + TOP_MARGIN);

    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let (response, painter) =
                ui.allocate_painter(vec2(canvas_w, canvas_h), egui::Sense::hover());
            let rect = response.rect;
            let origin = rect.min;

            painter.rect_filled(rect, CornerRadius::same(12), theme.bg);
            painter.rect_stroke(
                rect,
                CornerRadius::same(12),
                Stroke::new(1.0, theme.panel_border),
                StrokeKind::Inside,
            );

            let top = origin.y + TOP_MARGIN;
            let header_y = top + HEADER_ROW_H * 0.5;
            let jump_legend_top = top + HEADER_ROW_H;
            let content_top = jump_legend_top + jump_legend_h;

            let margin = 12.0;
            let left_card_x =
                origin.x + margin + left_out_w + if left_out_w > 0.0 { gap } else { 0.0 };
            let right_edge = origin.x + canvas_w - margin;
            let target_card_x = right_edge
                - right_out_w
                - if right_out_w > 0.0 { gap } else { 0.0 }
                - target_card_w;
            let middle_left = left_card_x + left_card_w + gap * 2.0;
            let middle_right = target_card_x - gap * 2.0;

            // Column headers.
            draw_text(
                &painter,
                pos2(left_card_x, header_y),
                Align2::LEFT_CENTER,
                "LOCAL HOST",
                FontId::proportional(10.0),
                theme.muted,
            );
            draw_text(
                &painter,
                pos2(middle_left, header_y),
                Align2::LEFT_CENTER,
                "JUMP HOSTS",
                FontId::proportional(10.0),
                theme.muted,
            );
            draw_text(
                &painter,
                pos2(target_card_x, header_y),
                Align2::LEFT_CENTER,
                "TARGET HOSTS",
                FontId::proportional(10.0),
                theme.muted,
            );

            let mut anchors: HashMap<String, Pos2> = HashMap::new();

            let local_rect = Rect::from_min_size(
                pos2(left_card_x, content_top),
                vec2(left_card_w, local_card_h),
            );
            let local = layout_card(
                local_rect,
                local_host_label(),
                &[
                    ("LISTENERS", &local_listeners),
                    ("EXITS", &local_exits_inside),
                ],
                &local_exits_outside,
                true,
                left_out_w,
                gap,
                &mut anchors,
            );

            let mut target_layouts = Vec::new();
            let mut target_top = content_top;
            for (target, natural_height) in targets.iter().zip(target_natural.iter()) {
                let rect = Rect::from_min_size(
                    pos2(target_card_x, target_top),
                    vec2(target_card_w, *natural_height),
                );
                let layout = layout_card(
                    rect,
                    target.target.label(),
                    &[
                        ("EXITS", &target.exits_inside),
                        ("LISTENERS", &target.listeners),
                    ],
                    &target.exits_outside,
                    false,
                    right_out_w,
                    gap,
                    &mut anchors,
                );
                target_layouts.push(layout);
                target_top += *natural_height + CARD_GAP;
            }

            // Jump node positions.
            let n_levels = jump_levels.values().copied().max().map_or(0, |max| max + 1);
            let graph_top = content_top + 24.0;
            let graph_bottom = content_top + diagram_h - 24.0;
            let mut jump_layouts = Vec::new();
            for (index, host) in jumps.iter().enumerate() {
                let level = jump_levels.get(host).copied().unwrap_or(0);
                let x = if n_levels <= 1 {
                    (middle_left + middle_right) * 0.5
                } else {
                    let span = (middle_right - middle_left - 40.0).max(1.0);
                    middle_left + 20.0 + span * level as f32 / (n_levels - 1) as f32
                };
                let peers: Vec<&HostInfo> = jumps
                    .iter()
                    .filter(|candidate| jump_levels.get(*candidate).copied().unwrap_or(0) == level)
                    .collect();
                let count = peers.len().max(1);
                let index_in_level = peers
                    .iter()
                    .position(|candidate| *candidate == host)
                    .unwrap_or(0);
                let y = if count <= 1 {
                    (graph_top + graph_bottom) * 0.5
                } else {
                    let span = (graph_bottom - graph_top - 40.0).max(1.0);
                    graph_top + 20.0 + span * (index_in_level as f32 + 1.0) / (count as f32 + 1.0)
                };
                jump_layouts.push(JumpLayout {
                    host: host.clone(),
                    index,
                    pos: pos2(x, y),
                });
            }
            let jump_positions: HashMap<HostInfo, Pos2> = jump_layouts
                .iter()
                .map(|jump| (jump.host.clone(), jump.pos))
                .collect();

            // Draw card backgrounds.
            draw_card(&painter, local.rect, &theme);
            for target in &target_layouts {
                draw_card(&painter, target.rect, &theme);
            }

            // Build and draw flow paths.
            for (index, flow) in flows.iter().enumerate() {
                let Some(start) = anchors.get(&listener_key(flow)).copied() else {
                    continue;
                };
                let Some(end) = anchors.get(&exit_key(flow)).copied() else {
                    continue;
                };
                let mut points = vec![start];
                for hop in &flow.jumps {
                    if let Some(position) = jump_positions.get(hop) {
                        points.push(*position);
                    }
                }
                if flow.exit_is_egress || !flow.exit_inside {
                    match flow.exit_side {
                        EndpointSide::Target => {
                            points.push(pos2(target_card_x - 8.0, end.y));
                        }
                        EndpointSide::Local => {
                            points.push(pos2(left_card_x + left_card_w + 8.0, end.y));
                        }
                    }
                }
                points.push(end);
                let sampled = route_points(&points);
                let color = theme.flows[index % theme.flows.len()];
                draw_flow(&painter, &sampled, color, flow.protocol);
            }

            // Jump host rings and number badges.
            for jump in &jump_layouts {
                painter.circle_stroke(jump.pos, 14.0, Stroke::new(2.2, theme.ring));
                painter.circle_filled(pos2(jump.pos.x, jump.pos.y - 25.0), 9.0, theme.jump_badge);
                painter.circle_stroke(
                    pos2(jump.pos.x, jump.pos.y - 25.0),
                    9.0,
                    Stroke::new(1.0, theme.teal),
                );
                draw_text(
                    &painter,
                    pos2(jump.pos.x, jump.pos.y - 25.0),
                    Align2::CENTER_CENTER,
                    (jump.index + 1).to_string(),
                    FontId::proportional(8.5),
                    theme.text,
                );
            }
            // Jump host legend.
            for (row, jump) in jump_layouts.iter().enumerate() {
                let y = jump_legend_top + 12.0 + row as f32 * JUMP_ROW_H;
                let chip = Rect::from_min_size(
                    pos2(middle_left, y - 11.0),
                    vec2((middle_right - middle_left).max(180.0), 22.0),
                );
                painter.rect_filled(chip, CornerRadius::same(11), theme.pill_fill);
                painter.rect_stroke(
                    chip,
                    CornerRadius::same(11),
                    Stroke::new(1.0, theme.pill_border),
                    StrokeKind::Inside,
                );
                painter.circle_filled(pos2(middle_left + 14.0, y), 8.0, theme.jump_badge);
                painter.circle_stroke(
                    pos2(middle_left + 14.0, y),
                    8.0,
                    Stroke::new(1.0, theme.teal),
                );
                draw_text(
                    &painter,
                    pos2(middle_left + 14.0, y),
                    Align2::CENTER_CENTER,
                    (jump.index + 1).to_string(),
                    FontId::proportional(8.5),
                    theme.text,
                );
                draw_text(
                    &painter,
                    pos2(middle_left + 30.0, y),
                    Align2::LEFT_CENTER,
                    &jump.host.label(),
                    FontId::monospace(9.5),
                    theme.sub,
                );
            }

            draw_card_contents(&painter, &local, true, &theme);
            for target in &target_layouts {
                draw_card_contents(&painter, target, false, &theme);
            }

            draw_legend(&painter, origin, canvas_w, canvas_h, &theme);
        });
}

fn gather_flows(state: &AppState) -> Vec<FlowInfo> {
    let mut seen = HashSet::new();
    let mut flows = Vec::new();
    for profile in &state.profiles {
        if !profile.state.is_active() {
            continue;
        }
        collect_profile_flows(profile, &mut seen, &mut flows);
    }
    flows
}

fn collect_profile_flows(
    profile: &ProfileState,
    seen: &mut HashSet<FlowInfo>,
    flows: &mut Vec<FlowInfo>,
) {
    let Some(topology) = &profile.topology else {
        return;
    };
    for flow in &topology.flows {
        if seen.insert(flow.clone()) {
            flows.push(flow.clone());
        }
    }
}

fn listener_key(flow: &FlowInfo) -> String {
    match flow.listener_side {
        EndpointSide::Local => format!("L:{}", flow.listener_label),
        EndpointSide::Target => format!("T:{}:{}", flow.target.label(), flow.listener_label),
    }
}

fn exit_key(flow: &FlowInfo) -> String {
    match flow.exit_side {
        EndpointSide::Local => {
            if flow.exit_is_egress {
                "L:egress".to_owned()
            } else {
                format!("L:{}", flow.exit_label)
            }
        }
        EndpointSide::Target => {
            if flow.exit_is_egress {
                format!("T:{}:egress", flow.target.label())
            } else {
                format!("T:{}:{}", flow.target.label(), flow.exit_label)
            }
        }
    }
}

fn push_unique(list: &mut Vec<EndpointItem>, endpoint: EndpointItem) {
    if !list.iter().any(|existing| existing.key == endpoint.key) {
        list.push(endpoint);
    }
}

fn endpoint_width(endpoint: &EndpointItem) -> f32 {
    if endpoint.egress {
        90.0
    } else {
        (endpoint.label.chars().count() as f32 * 6.2 + 34.0).clamp(90.0, 190.0)
    }
}

fn card_height(sections: &[(&'static str, usize)], outside_count: usize) -> f32 {
    let mut height = HEADER_H;
    let mut has_content = false;
    for (_, count) in sections {
        if *count == 0 {
            continue;
        }
        has_content = true;
        height += SECTION_H + *count as f32 * (ROW_H + ROW_GAP);
    }
    if outside_count > 0 {
        if has_content {
            height += OUTSIDE_GAP;
        }
        height += outside_count as f32 * (ROW_H + ROW_GAP);
    }
    height + CARD_PAD
}

#[allow(clippy::too_many_arguments)]
fn layout_card(
    rect: Rect,
    title: String,
    sections: &[(&'static str, &Vec<EndpointItem>)],
    outside: &[EndpointItem],
    left_side: bool,
    outside_w: f32,
    gap: f32,
    anchors: &mut HashMap<String, Pos2>,
) -> CardLayout {
    let mut cursor = rect.top() + HEADER_H;
    let mut section_layouts = Vec::new();
    let mut has_content = false;
    for (section_title, endpoints) in sections {
        if endpoints.is_empty() {
            continue;
        }
        has_content = true;
        let title_pos = pos2(rect.left() + CARD_PAD, cursor + 10.0);
        cursor += SECTION_H;
        let mut endpoint_layouts = Vec::new();
        for endpoint in *endpoints {
            let row_rect = Rect::from_min_size(
                pos2(rect.left() + CARD_PAD, cursor),
                vec2(rect.width() - CARD_PAD * 2.0, ROW_H),
            );
            let anchor = if left_side {
                pos2(row_rect.right(), row_rect.center().y)
            } else {
                pos2(row_rect.left(), row_rect.center().y)
            };
            anchors.insert(endpoint.key.clone(), anchor);
            endpoint_layouts.push(EndpointLayout {
                endpoint: endpoint.clone(),
                rect: row_rect,
            });
            cursor += ROW_H + ROW_GAP;
        }
        section_layouts.push(SectionLayout {
            title: section_title,
            title_pos,
            endpoints: endpoint_layouts,
        });
    }
    let mut outside_layouts = Vec::new();
    if !outside.is_empty() {
        if has_content {
            cursor += OUTSIDE_GAP;
        }
        for endpoint in outside {
            let row_rect = if left_side {
                Rect::from_min_size(
                    pos2(rect.left() - gap - outside_w, cursor),
                    vec2(outside_w, ROW_H),
                )
            } else {
                Rect::from_min_size(pos2(rect.right() + gap, cursor), vec2(outside_w, ROW_H))
            };
            let anchor = if left_side {
                pos2(row_rect.right(), row_rect.center().y)
            } else {
                pos2(row_rect.left(), row_rect.center().y)
            };
            anchors.insert(endpoint.key.clone(), anchor);
            outside_layouts.push(EndpointLayout {
                endpoint: endpoint.clone(),
                rect: row_rect,
            });
            cursor += ROW_H + ROW_GAP;
        }
    }
    CardLayout {
        rect,
        title,
        sections: section_layouts,
        outside: outside_layouts,
    }
}

fn draw_card(painter: &egui::Painter, rect: Rect, theme: &Palette) {
    painter.rect_filled(rect, CornerRadius::same(12), theme.card);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, theme.card_border),
        StrokeKind::Inside,
    );
}

fn draw_card_contents(
    painter: &egui::Painter,
    card: &CardLayout,
    left_side: bool,
    theme: &Palette,
) {
    let dot = if left_side {
        theme.teal
    } else {
        theme.target_dot
    };
    painter.circle_filled(
        pos2(card.rect.left() + 16.0, card.rect.top() + 22.0),
        4.0,
        dot,
    );
    draw_text(
        painter,
        pos2(card.rect.left() + 28.0, card.rect.top() + 22.0),
        Align2::LEFT_CENTER,
        &card.title,
        FontId::proportional(13.5),
        theme.text,
    );
    for section in &card.sections {
        draw_text(
            painter,
            section.title_pos,
            Align2::LEFT_CENTER,
            section.title,
            FontId::proportional(9.0),
            theme.muted,
        );
        for endpoint in &section.endpoints {
            draw_endpoint(painter, &endpoint.endpoint, endpoint.rect, theme);
        }
    }
    for endpoint in &card.outside {
        draw_endpoint(painter, &endpoint.endpoint, endpoint.rect, theme);
    }
}

fn draw_endpoint(painter: &egui::Painter, endpoint: &EndpointItem, rect: Rect, theme: &Palette) {
    let (fill, border, text_color, dot_color) = if endpoint.egress {
        (
            theme.egress_fill,
            theme.egress_border,
            theme.sub,
            theme.muted,
        )
    } else {
        (theme.pill_fill, theme.pill_border, theme.text, theme.muted)
    };
    painter.rect_filled(rect, CornerRadius::same(7), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    painter.circle_filled(pos2(rect.left() + 12.0, rect.center().y), 3.5, dot_color);
    if endpoint.egress {
        draw_text(
            painter,
            pos2(rect.left() + 24.0, rect.center().y),
            Align2::LEFT_CENTER,
            "egress",
            FontId::proportional(10.0),
            text_color,
        );
    } else {
        draw_text(
            painter,
            pos2(rect.left() + 24.0, rect.center().y),
            Align2::LEFT_CENTER,
            &endpoint.label,
            FontId::monospace(10.0),
            text_color,
        );
    }
}

fn route_points(points: &[Pos2]) -> Vec<Pos2> {
    if points.len() < 2 {
        return points.to_vec();
    }
    let mut sampled = Vec::new();
    sampled.push(points[0]);
    for pair in points.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let dx = (b.x - a.x) * 0.45;
        let c1 = pos2(a.x + dx, a.y);
        let c2 = pos2(b.x - dx, b.y);
        for step in 1..=16 {
            let t = step as f32 / 16.0;
            sampled.push(cubic(a, c1, c2, b, t));
        }
    }
    sampled
}

fn cubic(a: Pos2, b: Pos2, c: Pos2, d: Pos2, t: f32) -> Pos2 {
    let mt = 1.0 - t;
    let x = mt * mt * mt * a.x + 3.0 * mt * mt * t * b.x + 3.0 * mt * t * t * c.x + t * t * t * d.x;
    let y = mt * mt * mt * a.y + 3.0 * mt * mt * t * b.y + 3.0 * mt * t * t * c.y + t * t * t * d.y;
    pos2(x, y)
}

fn draw_flow(painter: &egui::Painter, points: &[Pos2], color: Color32, protocol: FlowProtocol) {
    if points.len() < 2 {
        return;
    }
    draw_flow_stroke(painter, points, color, protocol);
    let tip = *points.last().unwrap();
    let previous = points[points.len() - 2];
    draw_arrow(painter, previous, tip, color);
}

fn draw_flow_stroke(
    painter: &egui::Painter,
    points: &[Pos2],
    color: Color32,
    protocol: FlowProtocol,
) {
    if points.len() < 2 {
        return;
    }
    let stroke = Stroke::new(2.0, color);
    match protocol {
        FlowProtocol::Tcp => {
            painter.add(Shape::line(points.to_vec(), stroke));
        }
        FlowProtocol::Socks => {
            painter.extend(Shape::dashed_line_with_offset(
                points,
                stroke,
                &[8.0],
                &[5.0],
                0.0,
            ));
        }
        FlowProtocol::Http => {
            painter.extend(Shape::dashed_line_with_offset(
                points,
                stroke,
                &[2.0],
                &[4.0],
                0.0,
            ));
        }
        FlowProtocol::Web => {
            painter.extend(Shape::dashed_line_with_offset(
                points,
                stroke,
                &[10.0, 2.0],
                &[4.0, 4.0],
                0.0,
            ));
        }
    }
}

fn draw_arrow(painter: &egui::Painter, from: Pos2, tip: Pos2, color: Color32) {
    let delta = tip - from;
    let length = delta.length();
    if length < 0.1 {
        return;
    }
    let dir = delta / length;
    let perp = vec2(-dir.y, dir.x);
    let base = tip - dir * 8.0;
    let left = base + perp * 4.0;
    let right = base - perp * 4.0;
    painter.add(Shape::convex_polygon(
        vec![tip, left, right],
        color,
        Stroke::NONE,
    ));
}

fn draw_legend(
    painter: &egui::Painter,
    origin: Pos2,
    canvas_w: f32,
    canvas_h: f32,
    theme: &Palette,
) {
    let top = origin.y + canvas_h - LEGEND_H;
    painter.line_segment(
        [
            pos2(origin.x + 16.0, top),
            pos2(origin.x + canvas_w - 16.0, top),
        ],
        Stroke::new(1.0, theme.panel_border),
    );
    draw_text(
        painter,
        pos2(origin.x + 24.0, top + 16.0),
        Align2::LEFT_CENTER,
        "LEGEND",
        FontId::proportional(9.5),
        theme.muted,
    );
    let row_y = top + 38.0;
    let neutral = theme.legend_neutral;
    let mut x = origin.x + 24.0;
    for (protocol, label) in [
        (FlowProtocol::Tcp, "tcp"),
        (FlowProtocol::Socks, "socks"),
        (FlowProtocol::Http, "http"),
        (FlowProtocol::Web, "web"),
    ] {
        let sample = [pos2(x, row_y), pos2(x + 28.0, row_y)];
        draw_flow_stroke(painter, &sample, neutral, protocol);
        draw_text(
            painter,
            pos2(x + 36.0, row_y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(10.0),
            theme.sub,
        );
        x += 96.0;
    }
    painter.circle_stroke(pos2(x + 8.0, row_y), 6.0, Stroke::new(2.0, theme.ring));
    draw_text(
        painter,
        pos2(x + 22.0, row_y),
        Align2::LEFT_CENTER,
        "jump host",
        FontId::proportional(10.0),
        theme.sub,
    );
    x += 100.0;
    let egress_rect = Rect::from_min_size(pos2(x, row_y - 12.0), vec2(54.0, 24.0));
    painter.rect_filled(egress_rect, CornerRadius::same(7), theme.egress_fill);
    painter.rect_stroke(
        egress_rect,
        CornerRadius::same(7),
        Stroke::new(1.0, theme.egress_border),
        StrokeKind::Inside,
    );
    draw_text(
        painter,
        egress_rect.center(),
        Align2::CENTER_CENTER,
        "egress",
        FontId::proportional(10.0),
        theme.sub,
    );
    x += 72.0;
    for color in theme.flows {
        painter.circle_filled(pos2(x, row_y), 4.5, color);
        x += 18.0;
    }
    draw_text(
        painter,
        pos2(x + 8.0, row_y),
        Align2::LEFT_CENTER,
        "color = connection",
        FontId::proportional(10.0),
        theme.sub,
    );
}

fn draw_text(
    painter: &egui::Painter,
    pos: Pos2,
    anchor: Align2,
    text: impl ToString,
    font: FontId,
    color: Color32,
) {
    painter.text(pos, anchor, text, font, color);
}

fn local_host_label() -> String {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_owned());
    format!("{user}@local")
}
