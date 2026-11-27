//! Word's paragraph list counters are shared by instances of an abstract list.
//! A start override is consumed by its concrete instance. A parent that appears
//! only in a child's label can display its abstract start while counting from
//! the instance's nested level definition.
use super::{AbstractNumbering, LevelOverride, NumberingInstance, numbering_level_restarts_after};
use std::collections::{HashMap, HashSet};

pub(super) const LEVEL_COUNT: usize = 9;

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum LevelCounter {
  #[default]
  Unused,
  Restart(i32),
  Counted {
    label: i32,
    value: i32,
  },
}

impl LevelCounter {
  pub(super) fn label(&self) -> Option<i32> {
    match *self {
      Self::Counted { label, .. } => Some(label),
      _ => None,
    }
  }
}

#[derive(Clone, Debug, Default)]
pub(super) struct NumberingCounterState {
  lists: HashMap<i32, [LevelCounter; LEVEL_COUNT]>,
  initialized_start_overrides: HashSet<(i32, i32)>,
}

impl NumberingCounterState {
  #[cfg(test)]
  pub(super) fn is_empty(&self) -> bool {
    self.lists.is_empty()
  }

  pub(super) fn advance(
    &mut self,
    num_id: i32,
    instance: &NumberingInstance,
    definition: &AbstractNumbering,
    index: usize,
  ) -> (i32, &[LevelCounter]) {
    let levels = self.lists.entry(instance.abstract_num_id).or_default();
    let level_index = index as i32;
    let explicit_start = instance.overrides.get(&level_index).and_then(|v| v.start);
    let first_override = explicit_start.filter(|_| {
      self
        .initialized_start_overrides
        .insert((num_id, level_index))
    });

    for (parent, state) in levels[..index].iter_mut().enumerate() {
      let key = parent as i32;
      let base = definition.levels.get(&key);
      let concrete = instance.overrides.get(&key);
      if base.is_none() && concrete.and_then(|v| v.level.as_ref()).is_none() {
        continue;
      }
      if first_override.is_some() && concrete.is_some_and(|v| v.start.is_some()) {
        // Starting this instance at a child level also consumes the pending
        // start overrides above it. Reading an ancestor's placeholder alone
        // leaves its explicit restart available for its first numbered item.
        self.initialized_start_overrides.insert((num_id, key));
      }
      let base = base.map_or(0, |v| v.start);
      let label = match *state {
        LevelCounter::Counted { .. } => continue,
        LevelCounter::Unused => base,
        LevelCounter::Restart(start) => start,
      };
      *state = LevelCounter::Counted {
        label,
        value: restart_value(concrete, base),
      };
    }

    let base = definition.levels.get(&level_index).map_or(0, |v| v.start);
    let value = first_override.unwrap_or_else(|| match levels[index] {
      LevelCounter::Unused => base,
      LevelCounter::Restart(start) => start,
      LevelCounter::Counted { value, .. } => value.saturating_add(1),
    });
    levels[index] = LevelCounter::Counted {
      label: value,
      value,
    };
    for (child, state) in levels.iter_mut().enumerate().skip(index + 1) {
      let key = child as i32;
      // Word takes lvlRestart from the abstract level, even when the
      // concrete instance supplies replacement formatting for that level.
      let level = definition.levels.get(&key);
      if level.is_none_or(|level| numbering_level_restarts_after(level, key, level_index)) {
        // Another instance may supply the next paragraph. Preserve the start
        // chosen by the instance whose parent triggered this restart.
        *state = LevelCounter::Restart(restart_value(
          instance.overrides.get(&key),
          level.map_or(0, |v| v.start),
        ));
      }
    }
    (value, levels)
  }
}

fn restart_value(concrete: Option<&LevelOverride>, base: i32) -> i32 {
  concrete
    .and_then(|v| {
      v.start
        .or_else(|| v.level.as_ref().map(|level| level.start))
    })
    .unwrap_or(base)
}
