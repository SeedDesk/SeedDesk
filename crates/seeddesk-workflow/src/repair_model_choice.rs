//! Which model an automatic repair runs on.
//!
//! The Mutator's new-chat picker is the only ranking: its rows, top to bottom,
//! as `src/agent_models.json` lists them. A repair whose model failed climbs
//! one row, and within that row it is handed a random model that can run now,
//! so no model is favoured merely for standing first. The top row offering a
//! model of an enabled provider is as high as a repair climbs: a failure there
//! goes to another random model of that same row. Rows without a model that
//! can run are climbed past, and escalation never goes down, so the picker's
//! bottom row is never entered.
//!
//! The merge manager's repairs and the flake hunt's repair chats both choose
//! here, so the two never disagree about where a repair goes.

use crate::merge_manager_protocol::{RepairBackend, RepairModel};
use crate::provider_usage::ProviderCapacity;

pub struct RepairCandidates<'a> {
    /// Whether the person enabled a provider in Mutator Settings →
    /// Providers.
    pub enabled: &'a dyn Fn(RepairBackend) -> bool,
    pub capacity: &'a dyn Fn(RepairModel) -> ProviderCapacity,
    /// Models found exhausted since the repair's last capacity wait.
    pub exhausted: &'a [RepairModel],
    /// Models that failed with unknown usage since the last capacity wait; skipped while usage
    /// stays unknown so a fast-refusing provider isn't retried without a pause.
    pub unknown_failures: &'a [RepairModel],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairModelSelection {
    Model(RepairModel),
    /// Every enabled model of the top enabled row is exhausted, or failed
    /// while its usage could not be read: the repair waits.
    CapacityUnavailable,
    NoProviderEnabled,
}

impl RepairCandidates<'_> {
    /// Excludes security models because repairs cannot verify per-account model access.
    pub fn may_run(&self, model: RepairModel) -> bool {
        model.spec().is_some_and(|spec| {
            spec.security_priority.is_none()
                && spec.backend.is_some_and(|backend| {
                    // Pi chats use the person's own endpoint and are never repair targets.
                    backend != crate::merge_manager_protocol::RepairBackend::Pi
                        && (self.enabled)(backend)
                })
        })
    }

    pub fn top_row(&self) -> Option<(usize, Vec<RepairModel>)> {
        RepairModel::picker_rows()
            .enumerate()
            .map(|(index, row)| {
                (
                    index,
                    row.iter()
                        .copied()
                        .filter(|model| self.may_run(*model))
                        .collect::<Vec<_>>(),
                )
            })
            .find(|(_, models)| !models.is_empty())
    }

    pub fn can_take(&self, model: RepairModel) -> bool {
        self.may_run(model)
            && !self.exhausted.contains(&model)
            && match (self.capacity)(model) {
                ProviderCapacity::Unavailable | ProviderCapacity::Included(0) => false,
                ProviderCapacity::Unknown => !self.unknown_failures.contains(&model),
                ProviderCapacity::Credits | ProviderCapacity::Included(_) => true,
            }
    }

    /// True for Codex credits-only or catalog-flagged models (e.g. Claude Fable) that may bill
    /// credits despite included usage.
    pub fn may_cost_money(&self, model: RepairModel) -> bool {
        (self.capacity)(model) == ProviderCapacity::Credits
            || model.spec().is_some_and(|spec| spec.may_bill_credits)
    }

    /// The model a repair with no model of its own starts on: a random one
    /// of the top enabled row that can take it. A repair whose model is
    /// retired or a legacy record starts here too.
    pub fn first_model(&self, pick: &mut dyn FnMut(usize) -> usize) -> RepairModelSelection {
        self.choose(None, pick)
    }

    /// Moves from a failed or ineligible model to a random eligible one in the row above (skipping
    /// empty rows), cycles within the top enabled row, or resets off-picker models to the top
    /// enabled row.
    pub fn next_model(
        &self,
        from: RepairModel,
        pick: &mut dyn FnMut(usize) -> usize,
    ) -> RepairModelSelection {
        self.choose(Some(from), pick)
    }

    fn choose(
        &self,
        from: Option<RepairModel>,
        pick: &mut dyn FnMut(usize) -> usize,
    ) -> RepairModelSelection {
        let rows = RepairModel::picker_rows().collect::<Vec<_>>();
        let Some((top, _)) = self.top_row() else {
            return RepairModelSelection::NoProviderEnabled;
        };
        let target = from
            .and_then(RepairModel::picker_row)
            .filter(|row| *row > top)
            .map_or(top, |row| row - 1);
        for row in (top..=target).rev() {
            let able = rows[row]
                .iter()
                .copied()
                .filter(|model| self.can_take(*model))
                .collect::<Vec<_>>();
            // Prefer free models; paid/credit-billing models are only used on the top row when no
            // free model can take it.
            let included = able
                .iter()
                .copied()
                .filter(|model| !self.may_cost_money(*model))
                .collect::<Vec<_>>();
            let mut pool = if !included.is_empty() {
                included
            } else if row == top {
                able
            } else {
                continue;
            };
            if pool.len() > 1 {
                pool.retain(|model| Some(*model) != from);
            }
            if !pool.is_empty() {
                return RepairModelSelection::Model(pool[pick(pool.len()) % pool.len()]);
            }
        }
        RepairModelSelection::CapacityUnavailable
    }
}

pub fn random_index(count: usize) -> usize {
    let Ok(count) = u128::try_from(count) else {
        return 0;
    };
    if count == 0 {
        return 0;
    }
    let value = u128::from_le_bytes(*uuid::Uuid::new_v4().as_bytes());
    usize::try_from(value % count).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_manager_protocol::RepairBackend::{Claude, Codex, Gemini};

    const ALL: [RepairBackend; 3] = [Codex, Claude, Gemini];

    fn rows() -> Vec<&'static [RepairModel]> {
        RepairModel::picker_rows().collect()
    }

    fn is_security(model: RepairModel) -> bool {
        model.security_offering().is_some()
    }

    fn reachable(
        choose: impl Fn(&mut dyn FnMut(usize) -> usize) -> RepairModelSelection,
    ) -> Vec<RepairModel> {
        let mut count = None;
        let RepairModelSelection::Model(_) = choose(&mut |n| {
            count = Some(n);
            0
        }) else {
            return Vec::new();
        };
        let count = count.unwrap();
        (0..count)
            .map(|index| match choose(&mut |_| index) {
                RepairModelSelection::Model(model) => model,
                other => panic!("pick {index} changed the outcome to {other:?}"),
            })
            .collect()
    }

    fn candidates<'a>(
        enabled: &'a dyn Fn(RepairBackend) -> bool,
        capacity: &'a dyn Fn(RepairModel) -> ProviderCapacity,
    ) -> RepairCandidates<'a> {
        RepairCandidates {
            enabled,
            capacity,
            exhausted: &[],
            unknown_failures: &[],
        }
    }

    /// Each failure climbs exactly one row, and the choice within the row is
    /// the random source's: every model of the row that costs nothing is
    /// reachable, the first no more than any other.
    #[test]
    fn a_failure_climbs_one_row_to_a_random_model_of_it() {
        let enabled = |backend| ALL.contains(&backend);
        let capacity = |_| ProviderCapacity::Included(50);
        let choice = candidates(&enabled, &capacity);
        let rows = rows();
        for (row, models) in rows.iter().enumerate().skip(1) {
            let above = rows[row - 1]
                .iter()
                .copied()
                .filter(|model| choice.may_run(*model) && !choice.may_cost_money(*model))
                .collect::<Vec<_>>();
            for from in *models {
                let mut reached = reachable(|pick| choice.next_model(*from, pick));
                reached.sort();
                let mut expected = above.clone();
                expected.sort();
                assert_eq!(reached, expected, "from {}", from.label());
            }
        }
    }

    #[test]
    fn the_top_row_cycles_to_another_random_model_of_its_own() {
        let enabled = |backend| ALL.contains(&backend);
        let capacity = |_| ProviderCapacity::Included(50);
        let choice = candidates(&enabled, &capacity);
        let top = rows()[0];
        assert!(top.len() > 1, "the top row needs two models to cycle");
        for from in top {
            let mut reached = reachable(|pick| choice.next_model(*from, pick));
            reached.sort();
            let mut expected = top
                .iter()
                .copied()
                .filter(|model| model != from && !choice.may_cost_money(*model))
                .collect::<Vec<_>>();
            expected.sort();
            assert_eq!(reached, expected, "from {}", from.label());
        }
        // The only model of the row that can take it is retried.
        let only = top[0];
        let alone = |model| {
            if model == only {
                ProviderCapacity::Included(5)
            } else {
                ProviderCapacity::Unavailable
            }
        };
        assert_eq!(
            candidates(&enabled, &alone).next_model(only, &mut |_| 0),
            RepairModelSelection::Model(only)
        );
    }

    #[test]
    fn disabled_providers_and_security_models_are_never_chosen() {
        let capacity = |_| ProviderCapacity::Included(50);
        for mask in 0..8_u8 {
            let enabled = move |backend: RepairBackend| {
                ALL.iter()
                    .position(|candidate| *candidate == backend)
                    .is_some_and(|bit| mask & (1 << bit) != 0)
            };
            let choice = candidates(&enabled, &capacity);
            let starts = RepairModel::CATALOGUED
                .into_iter()
                .chain([RepairModel::LegacyUnspecified]);
            for from in starts.map(Some).chain([None]) {
                let chosen = reachable(|pick| match from {
                    Some(from) => choice.next_model(from, pick),
                    None => choice.first_model(pick),
                });
                for model in &chosen {
                    assert!(!model.is_retired_provider(), "{}", model.label());
                    assert!(enabled(model.backend().unwrap()), "{}", model.label());
                    assert!(!is_security(*model), "{}", model.label());
                }
                if mask == 0 {
                    assert_eq!(
                        from.map_or_else(
                            || choice.first_model(&mut |_| 0),
                            |from| choice.next_model(from, &mut |_| 0)
                        ),
                        RepairModelSelection::NoProviderEnabled
                    );
                }
            }
        }
        let all_enabled = |backend| ALL.contains(&backend);
        let choice = candidates(&all_enabled, &capacity);
        for retired in [
            RepairModel::CursorSol,
            RepairModel::CursorOpus,
            RepairModel::CursorGrok46,
            RepairModel::CursorKimi,
            RepairModel::CursorGrok,
            RepairModel::CursorAuto,
        ] {
            assert!(!choice.may_run(retired), "{}", retired.label());
            assert!(!choice.can_take(retired), "{}", retired.label());
        }
    }

    #[test]
    fn the_bottom_security_row_climbs_up_and_is_never_entered() {
        let enabled = |backend| ALL.contains(&backend);
        let capacity = |_| ProviderCapacity::Included(50);
        let choice = candidates(&enabled, &capacity);
        let rows = rows();
        let bottom = rows.len() - 1;
        assert!(rows[bottom].iter().all(|model| is_security(*model)));
        for from in rows[bottom] {
            for model in reachable(|pick| choice.next_model(*from, pick)) {
                assert_eq!(
                    model.picker_row(),
                    Some(bottom - 1),
                    "from {}",
                    from.label()
                );
            }
        }
    }

    #[test]
    fn rows_without_capacity_are_climbed_past_until_the_top_row_is_out() {
        let enabled = |backend| ALL.contains(&backend);
        let rows = rows();
        let from = rows[rows.len() - 1][0];
        let only_top = |model: RepairModel| {
            if model.picker_row() == Some(0) {
                ProviderCapacity::Included(10)
            } else {
                ProviderCapacity::Unavailable
            }
        };
        for model in reachable(|pick| candidates(&enabled, &only_top).next_model(from, pick)) {
            assert!(model.is_flagship(), "{}", model.label());
        }
        let exhausted = rows[0].to_vec();
        let choice = RepairCandidates {
            exhausted: &exhausted,
            ..candidates(&enabled, &only_top)
        };
        assert_eq!(
            choice.next_model(from, &mut |_| 0),
            RepairModelSelection::CapacityUnavailable
        );
    }

    #[test]
    fn unknown_failures_across_the_whole_top_row_wait() {
        let enabled = |backend| ALL.contains(&backend);
        let unknown = |_| ProviderCapacity::Unknown;
        let top = rows()[0].to_vec();
        let (failed, rest) = top.split_at(1);
        let choice = RepairCandidates {
            unknown_failures: failed,
            ..candidates(&enabled, &unknown)
        };
        let mut reached = reachable(|pick| choice.next_model(rest[0], pick));
        reached.sort();
        let mut expected = rest[1..]
            .iter()
            .copied()
            .filter(|model| !choice.may_cost_money(*model))
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(reached, expected);
        let choice = RepairCandidates {
            unknown_failures: &top,
            ..candidates(&enabled, &unknown)
        };
        assert_eq!(
            choice.next_model(top[0], &mut |_| 0),
            RepairModelSelection::CapacityUnavailable
        );
        // A known reading since makes the model eligible again.
        let known = |model| {
            if model == top[0] {
                ProviderCapacity::Included(20)
            } else {
                ProviderCapacity::Unknown
            }
        };
        let choice = RepairCandidates {
            unknown_failures: &top,
            ..candidates(&enabled, &known)
        };
        assert_eq!(
            choice.next_model(top[1], &mut |_| 0),
            RepairModelSelection::Model(top[0])
        );
    }

    #[test]
    fn credits_are_used_last_and_only_in_the_top_row() {
        let enabled = |backend| ALL.contains(&backend);
        let rows = rows();
        let codex_top = rows[0]
            .iter()
            .copied()
            .find(|model| model.backend() == Some(Codex))
            .unwrap();
        let credits_or = |rest: ProviderCapacity| {
            move |model: RepairModel| {
                if model.backend() == Some(Codex) {
                    ProviderCapacity::Credits
                } else {
                    rest
                }
            }
        };
        let some_included = credits_or(ProviderCapacity::Included(1));
        let choice = candidates(&enabled, &some_included);
        for from in RepairModel::PICKER {
            for model in reachable(|pick| choice.next_model(from, pick)) {
                assert_ne!(model.backend(), Some(Codex), "from {}", from.label());
            }
        }
        let none_included = credits_or(ProviderCapacity::Unavailable);
        let choice = candidates(&enabled, &none_included);
        assert_eq!(reachable(|pick| choice.first_model(pick)), vec![codex_top]);
        let budget = rows
            .iter()
            .position(|row| {
                row.iter().any(|model| model.backend() == Some(Codex))
                    && !row.contains(&codex_top)
                    && !row.iter().any(|model| is_security(*model))
            })
            .unwrap();
        let from = rows[budget + 1][0];
        assert_eq!(
            reachable(|pick| choice.next_model(from, pick)),
            vec![codex_top]
        );
    }

    /// Models marked in the catalog as potentially credit-billed (e.g., Claude Fable via extra
    /// usage) are treated like Codex credits regardless of included usage: avoided below the top
    /// row and used last there.
    #[test]
    fn a_model_that_may_bill_credits_is_used_last_and_only_in_the_top_row() {
        let enabled = |backend| ALL.contains(&backend);
        let rows = rows();
        let billed = |model: RepairModel| model.spec().is_some_and(|spec| spec.may_bill_credits);
        let fable = rows[0]
            .iter()
            .copied()
            .find(|model| billed(*model))
            .expect("the top row offers a model that may bill credits");
        assert_eq!(fable.backend(), Some(Claude));
        assert!(fable.label().contains("Fable"), "{}", fable.label());

        let room = |_| ProviderCapacity::Included(50);
        let choice = candidates(&enabled, &room);
        assert!(choice.may_cost_money(fable));
        assert!(!reachable(|pick| choice.first_model(pick)).contains(&fable));
        for from in RepairModel::PICKER {
            assert!(
                !reachable(|pick| choice.next_model(from, pick)).contains(&fable),
                "from {}",
                from.label()
            );
        }

        let only_fable = |model: RepairModel| {
            if billed(model) {
                ProviderCapacity::Included(50)
            } else {
                ProviderCapacity::Unavailable
            }
        };
        let choice = candidates(&enabled, &only_fable);
        assert_eq!(reachable(|pick| choice.first_model(pick)), vec![fable]);
        assert_eq!(
            reachable(|pick| choice.next_model(rows[1][0], pick)),
            vec![fable]
        );
    }

    #[test]
    fn first_repairs_and_retired_models_start_in_the_top_enabled_row() {
        let enabled = |backend| backend != Codex;
        let capacity = |_| ProviderCapacity::Included(50);
        let choice = candidates(&enabled, &capacity);
        let mut expected = rows()[0]
            .iter()
            .copied()
            .filter(|model| model.backend() != Some(Codex) && !choice.may_cost_money(*model))
            .collect::<Vec<_>>();
        expected.sort();
        let mut first = reachable(|pick| choice.first_model(pick));
        first.sort();
        assert_eq!(first, expected);
        for retired in RepairModel::CATALOGUED
            .into_iter()
            .filter(|model| model.picker_row().is_none())
            .chain([RepairModel::LegacyUnspecified])
        {
            let mut reached = reachable(|pick| choice.next_model(retired, pick));
            reached.sort();
            assert_eq!(reached, expected, "{}", retired.label());
        }
    }

    #[test]
    fn random_indices_stay_below_their_count() {
        assert_eq!(random_index(0), 0);
        for count in 1..20 {
            assert!(random_index(count) < count);
        }
    }
}
