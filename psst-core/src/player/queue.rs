use std::collections::VecDeque;

use rand::prelude::SliceRandom;

use super::PlaybackItem;

#[derive(Default, Debug)]
pub enum QueueBehavior {
    #[default]
    Sequential,
    Random,
    LoopTrack,
    LoopAll,
}

pub struct Queue {
    items: Vec<PlaybackItem>,
    user_items: VecDeque<PlaybackItem>,
    position: usize,
    positions: Vec<usize>,
    behavior: QueueBehavior,
}

impl Queue {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            user_items: VecDeque::new(),
            position: 0,
            positions: Vec::new(),
            behavior: QueueBehavior::default(),
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.user_items.clear();
        self.positions.clear();
        self.position = 0;
    }

    pub fn fill(&mut self, items: Vec<PlaybackItem>, position: usize) {
        self.positions.clear();
        self.items = items;
        self.position = position;
        self.compute_positions();
    }

    pub fn add(&mut self, item: PlaybackItem) {
        self.user_items.push_back(item);
    }

    fn handle_added_queue(&mut self) {
        if self.position >= self.positions.len() {
            return;
        }
        if let Some(item) = self.user_items.pop_front() {
            self.positions.insert(self.position + 1, self.items.len());
            self.items.push(item);
        }
    }

    pub fn set_behaviour(&mut self, behavior: QueueBehavior) {
        self.behavior = behavior;
        self.compute_positions();
    }

    fn compute_positions(&mut self) {
        // In the case of switching away from shuffle, the position should be set back to
        // where it appears in the actual playlist order.
        let playlist_position = self
            .positions
            .get(self.position)
            .copied()
            .unwrap_or(self.position);
        // Start with an ordered 1:1 mapping.
        self.positions = (0..self.items.len()).collect();

        if let QueueBehavior::Random = self.behavior {
            // Swap the current position with the first item, so we will start from the
            // beginning, with the full queue ahead of us.  Then shuffle the rest of the
            // items and set the position to 0.
            if playlist_position >= self.positions.len() {
                self.position = self.positions.len();
                return;
            }
            if self.positions.len() > 1 {
                self.positions.swap(0, playlist_position);
                self.positions[1..].shuffle(&mut rand::rng());
            }
            self.position = 0;
        } else {
            self.position = playlist_position;
        }
    }

    pub fn skip_to_previous(&mut self) {
        self.position = self.previous_position();
    }

    pub fn skip_to_next(&mut self) {
        self.handle_added_queue();
        self.position = self.next_position();
    }

    pub fn skip_to_following(&mut self) {
        if !matches!(self.behavior, QueueBehavior::LoopTrack) {
            self.handle_added_queue();
        }
        self.position = self.following_position();
    }

    pub fn get_current(&self) -> Option<&PlaybackItem> {
        let position = self.positions.get(self.position).copied()?;
        self.items.get(position)
    }

    pub fn get_following(&self) -> Option<&PlaybackItem> {
        self.get_current()?;
        if !matches!(self.behavior, QueueBehavior::LoopTrack) {
            if let Some(next) = self.user_items.front() {
                return Some(next);
            }
        }
        self.items
            .get(*self.positions.get(self.following_position())?)
    }

    fn previous_position(&self) -> usize {
        match self.behavior {
            QueueBehavior::Sequential
            | QueueBehavior::Random
            | QueueBehavior::LoopTrack
            | QueueBehavior::LoopAll => self.position.saturating_sub(1),
        }
    }

    fn next_position(&self) -> usize {
        let next = self.position.saturating_add(1);
        if matches!(self.behavior, QueueBehavior::LoopAll) && next >= self.items.len() {
            0
        } else {
            next.min(self.items.len())
        }
    }

    fn following_position(&self) -> usize {
        match self.behavior {
            QueueBehavior::LoopTrack => self.position,
            _ => self.next_position(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::normalize::NormalizationLevel,
        item_id::{ItemId, ItemIdType},
    };

    fn track(id: u128) -> PlaybackItem {
        PlaybackItem {
            item_id: ItemId::new(id, ItemIdType::Track),
            norm_level: NormalizationLevel::Track,
        }
    }

    #[test]
    fn preload_matches_actual_queue() {
        let mut q = Queue::new();
        q.fill(vec![track(1), track(2)], 0);
        assert_eq!(q.get_following(), Some(&track(2)));
        q.add(track(3));
        q.add(track(4));
        q.set_behaviour(QueueBehavior::LoopTrack);
        q.skip_to_following();
        assert_eq!(q.get_following(), Some(&track(1)));
        q.set_behaviour(QueueBehavior::Sequential);
        for id in [3, 4, 2] {
            assert_eq!(q.get_following(), Some(&track(id)));
            q.skip_to_following();
            assert_eq!(q.get_current(), Some(&track(id)));
        }
        assert!(q.get_following().is_none());
    }

    #[test]
    fn empty_loop_and_shuffle_boundaries() {
        let mut q = Queue::new();
        q.set_behaviour(QueueBehavior::LoopAll);
        q.skip_to_next();
        assert!(q.get_following().is_none());
        q.fill(vec![track(1), track(2)], 1);
        assert_eq!(q.get_following(), Some(&track(1)));
        q.set_behaviour(QueueBehavior::Random);
        q.set_behaviour(QueueBehavior::Random);
        assert_eq!(q.get_current(), Some(&track(2)));
        q.set_behaviour(QueueBehavior::Sequential);
        q.skip_to_next();
        q.set_behaviour(QueueBehavior::Random);
        assert!(q.get_current().is_none());
    }
}
