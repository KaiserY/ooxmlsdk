//! Before Word 2013 the body column containing the reference also owns the
//! note. A single paragraph can span several of these independent areas.
use super::*;

type Slot = (usize, usize);
pub(in super::super) type Reservations = HashMap<Slot, f32>;

pub(in super::super) fn applies(document: &DocxDocument, flow: FlowContext) -> bool {
  flow.compatibility_mode < 15
    && flow.columns.count > 1
    && document
      .footnote_positions
      .get(flow.section_index)
      .is_none_or(|position| *position == w::FootnotePositionValues::PageBottom)
}

pub(in super::super) fn has_notes(page: &Page, section: usize) -> bool {
  page
    .footnote_column_plans
    .iter()
    .any(|plan| plan.body_column.is_some_and(|(owner, _)| owner == section))
}

fn committed(page: &Page, section: usize, column: usize) -> Option<&Plan> {
  page
    .footnote_column_plans
    .iter()
    .rev()
    .find(|plan| plan.body_column == Some((section, column)))
    .map(Rc::as_ref)
}

pub(in super::super) fn reserve(page: &Page, index: usize, mut flow: FlowContext) -> FlowContext {
  let height = page
    .column_footnote_reservations
    .as_ref()
    .and_then(|slots| slots.get(&(index, flow.column_index)).copied())
    .or_else(|| committed(page, flow.section_index, flow.column_index).map(|area| area.height_pt))
    .unwrap_or(0.0);
  flow.page_footnote_height_pt = height;
  flow.content_bottom = flow
    .content_bottom
    .min(flow.body_content_bottom_pt - height);
  flow
}

fn build_area(
  document: &DocxDocument,
  ids: Vec<i64>,
  flow: FlowContext,
  metrics: &mut TextMetrics,
) -> Option<Rc<Plan>> {
  // The body column already accounts for facing pages and binding gutters.
  // Give the ordinary note formatter that exact rectangle as one text area.
  let setup = PageSetup {
    margin_left_pt: flow.content_left_pt,
    margin_right_pt: flow.setup.width_pt - flow.content_left_pt - flow.content_width,
    gutter_pt: 0.0,
    mirror_margins: false,
    ..flow.setup
  };
  build(
    document,
    ids,
    SectionColumns::default(),
    FlowContext { setup, ..flow },
    Some((flow.section_index, flow.column_index)),
    metrics,
  )
}

impl RootFrameLayout<'_> {
  pub(in super::super) fn format_legacy_column_notes(
    &mut self,
    pending: &[i64],
    flow: &mut FlowContext,
    mut format: impl FnMut(&mut Self, &mut FlowContext),
  ) -> bool {
    let checkpoint = *self.checkpoints.last().expect("body block checkpoint");
    let start = checkpoint.page_index;
    let initial = self.current.clone();
    let mut limits = Reservations::default();
    let mut areas = Vec::<(Slot, Rc<Plan>)>::new();
    let mut previous = HashMap::<i64, Slot>::default();
    // Locate the references without charging this block up front. Each
    // additional note may require a forward move followed by a keep limit.
    // Fall back to ordinary note follows for an oversized or unstable area.
    for _ in 0..(2 * pending.len() + 2).min(32) {
      let mut reservations = limits.clone();
      for (slot, plan) in &areas {
        let height = reservations.entry(*slot).or_default();
        *height = height.max(plan.height_pt);
      }
      self.current.column_footnote_reservations = Some(Rc::new(reservations));
      format(self, flow);
      let owners =
        self.footnote_reference_locations(pending, start, |index, page, item, top, _| {
          // Use the flow boundary, since hanging indents and raised callouts
          // can place glyph ink outside the physical column.
          let column = page
            .column_paint_boundaries
            .iter()
            .filter(|mark| {
              mark.owner_section_index == checkpoint.section_index && mark.first_item_after <= item
            })
            .count();
          ((index, column), top)
        });
      if owners.len() == pending.len()
        && owners
          .iter()
          .all(|(id, (slot, _))| previous.get(id) == Some(slot))
      {
        for page in self
          .pages
          .iter_mut()
          .skip(start)
          .chain(std::iter::once(&mut self.current))
        {
          page.column_footnote_reservations = None;
        }
        for ((index, _), area) in areas {
          let page = self.pages.get_mut(index).unwrap_or(&mut self.current);
          page.footnote_column_plans.push(area);
        }
        self.emitted_footnotes.extend(pending);
        self.emitted_footnote_order.extend(pending);
        return true;
      }
      self
        .restore_layout_checkpoint(&checkpoint)
        .expect("column note checkpoint");
      self.current = initial.clone();
      *flow = checkpoint.flow;
      if owners.len() != pending.len() {
        return false;
      }
      let mut groups = std::collections::BTreeMap::<Slot, Vec<i64>>::new();
      for id in pending {
        let (mut slot, top) = owners[id];
        if let Some(&later) = previous.get(id).filter(|&&old| old > slot) {
          // Removing a note can pull back the very callout it displaced.
          // Retain that line boundary, leaving room for the preceding notes.
          let bottom = self
            .paragraph_follow_flow(*flow, start, slot.0)
            .body_content_bottom_pt;
          let limit = limits.entry(slot).or_default();
          *limit = limit.max(bottom - top);
          slot = later;
        }
        previous.insert(*id, slot);
        let ids = groups.entry(slot).or_insert_with(|| {
          if slot.0 == start
            && let Some(plan) = committed(&initial, flow.section_index, slot.1)
          {
            return plan.ids.clone();
          }
          Vec::new()
        });
        ids.push(*id);
      }
      areas.clear();
      for (slot, ids) in groups {
        let page_flow = self.paragraph_follow_flow(*flow, start, slot.0);
        let column_flow = flow_with_column(page_flow, slot.1);
        let Some(area) = build_area(self.document, ids, column_flow, &mut self.text_metrics) else {
          return false;
        };
        areas.push((slot, area));
      }
    }
    false
  }
}
