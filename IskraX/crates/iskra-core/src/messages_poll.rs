use super::{ActorId, Order, ProjectionError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_POLL_ANSWERS: usize = 20;
const MAX_POLL_OPERATIONS: usize = 4096;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollDefinition {
    pub question: String,
    pub answers: Vec<String>,
    pub max_selections: u8,
    pub undisclosed: bool,
}

impl PollDefinition {
    pub(super) fn validate(&self) -> Result<(), ProjectionError> {
        if self.question.trim().is_empty()
            || self.question.len() > 4096
            || !(2..=MAX_POLL_ANSWERS).contains(&self.answers.len())
            || !(1..=self.answers.len()).contains(&usize::from(self.max_selections))
            || self
                .answers
                .iter()
                .any(|answer| answer.trim().is_empty() || answer.len() > 1024)
        {
            return Err(ProjectionError::Format);
        }
        Ok(())
    }

    pub(super) fn accepts(&self, choices: &[u8]) -> bool {
        choices.len() <= usize::from(self.max_selections)
            && choices
                .iter()
                .all(|&choice| usize::from(choice) < self.answers.len())
    }
}

pub(super) fn valid_choices(choices: &[u8]) -> bool {
    choices.len() <= MAX_POLL_ANSWERS
        && choices
            .iter()
            .all(|&choice| usize::from(choice) < MAX_POLL_ANSWERS)
        && choices.iter().copied().collect::<BTreeSet<_>>().len() == choices.len()
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct PollActivity {
    votes: Vec<Vote>,
    ended: Option<Order>,
}

#[derive(Serialize, Deserialize)]
struct Vote {
    actor: ActorId,
    order: Order,
    choices: Vec<u8>,
}

impl PollActivity {
    pub(super) fn is_empty(&self) -> bool {
        self.votes.is_empty() && self.ended.is_none()
    }

    pub(super) fn ended(&self, created: Order) -> Option<Order> {
        self.ended.filter(|&order| order > created)
    }

    pub(super) fn end(&mut self, order: Order) {
        self.ended = Some(self.ended.map_or(order, |ended| ended.min(order)));
    }

    pub(super) fn vote(&mut self, actor: ActorId, order: Order, choices: Vec<u8>) {
        // Keep the same bounded prefix regardless of the order in which the relay
        // delivered votes. Older choices are needed when the close arrives late.
        let index = self.votes.partition_point(|vote| vote.order < order);
        if index < MAX_POLL_OPERATIONS {
            self.votes.insert(
                index,
                Vote {
                    actor,
                    order,
                    choices,
                },
            );
            self.votes.truncate(MAX_POLL_OPERATIONS);
        }
    }

    pub(super) fn clock(&self, created: Order) -> u64 {
        self.votes
            .last()
            .map_or(created.0, |vote| vote.order.0.max(created.0))
    }

    pub(super) fn tally(
        &self,
        poll: &PollDefinition,
        created: Order,
        viewer: ActorId,
    ) -> PollTally {
        let ended = self.ended(created);
        let mut latest = BTreeMap::new();
        for vote in &self.votes {
            if vote.order > created
                && ended.is_none_or(|end| vote.order < end)
                && poll.accepts(&vote.choices)
            {
                latest.insert(vote.actor, vote.choices.as_slice());
            }
        }
        let chosen = latest.get(&viewer).copied().unwrap_or_default().to_vec();
        let voters = latest
            .values()
            .filter(|choices| !choices.is_empty())
            .count();
        let mut counts = vec![0; poll.answers.len()];
        if ended.is_some() || (!poll.undisclosed && !chosen.is_empty()) {
            for choices in latest.values() {
                for &choice in choices.iter() {
                    counts[usize::from(choice)] += 1;
                }
            }
        }
        PollTally {
            ended: ended.is_some(),
            chosen,
            voters,
            counts,
        }
    }
}

#[derive(Eq, PartialEq, Serialize)]
pub struct PollTally {
    pub ended: bool,
    pub chosen: Vec<u8>,
    pub voters: usize,
    pub counts: Vec<usize>,
}
