// SPDX-License-Identifier: MIT

//! Which listed element a request names.
//!
//! The model scores one letter per element plus `none`. The prompt strings
//! are Skyfall's, byte for byte: the weights are fine-tuned on them
//! (github.com/PycKamil/skyfall, `Model.swift`, MIT).

use std::collections::VecDeque;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::litert::{Engine, Session};

/// The single-token ids the model was trained to answer with. Lowercase `n`
/// is left out: it is how `none` starts.
const IDS: &[u8; 51] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmopqrstuvwxyz";
pub const PER_ROUND: usize = IDS.len();
/// Prefilled lists kept for the next request on the same screen: three pages,
/// their final and the shuffled twin.
const SCREENS_KEPT: usize = 5;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Hash)]
pub struct Element {
    pub role: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Choice {
    /// Position in the request's `elements`; `None` when nothing fits.
    pub index: Option<usize>,
    /// The lower of the readings' probabilities.
    pub confidence: f64,
    /// Both readings, in screen order and shuffled, named the same element.
    pub agreed: bool,
    pub rounds: usize,
    pub model_ms: u64,
}

pub fn id(position: usize) -> &'static str {
    std::str::from_utf8(&IDS[position..=position]).expect("ids are ASCII")
}

pub fn screen_prompt(elements: &[&Element]) -> String {
    let lines: Vec<String> = elements
        .iter()
        .enumerate()
        .map(|(position, element)| {
            format!("{} {} \"{}\"", id(position), element.role, element.label)
        })
        .collect();
    format!(
        "<|turn>system\nYou pick the UI element for the next step of a task. Elements of the frontmost screen, one per line as id role \"label\":\n{}\nIf no listed element fits the task, answer none.\nReply with only the element id (a single letter), or none.<turn|>\n<|turn>user\n",
        lines.join("\n")
    )
}

pub fn task_prompt(task: &str) -> String {
    format!("{task}<turn|>\n<|turn>model\n")
}

/// Scores the next token after `screen` + `task`, one probability per target.
pub trait Scorer {
    fn score(&mut self, screen: &str, task: &str, targets: &[&str]) -> Result<Vec<f64>, String>;
}

pub struct ModelScorer {
    engine: Engine,
    screens: VecDeque<(String, Session)>,
}

impl ModelScorer {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            screens: VecDeque::new(),
        }
    }
}

impl Scorer for ModelScorer {
    fn score(&mut self, screen: &str, task: &str, targets: &[&str]) -> Result<Vec<f64>, String> {
        let position = match self.screens.iter().position(|(kept, _)| kept == screen) {
            Some(position) => position,
            None => {
                self.screens.truncate(SCREENS_KEPT - 1);
                self.screens
                    .push_front((screen.to_owned(), self.engine.session(screen)?));
                0
            }
        };
        self.screens[position].1.score(task, targets)
    }
}

/// The best of `candidates` (positions in `elements`, at most
/// [`PER_ROUND`]), or `None`, with its probability.
fn round(
    scorer: &mut dyn Scorer,
    elements: &[Element],
    candidates: &[usize],
    task: &str,
) -> Result<(Option<usize>, f64), String> {
    let listed: Vec<&Element> = candidates.iter().map(|&index| &elements[index]).collect();
    let mut targets: Vec<&str> = (0..listed.len()).map(id).collect();
    targets.push("none");
    let scores = scorer.score(&screen_prompt(&listed), &task_prompt(task), &targets)?;
    if scores.len() != targets.len() || scores.iter().any(|score| !score.is_finite()) {
        return Err("the model gave no usable scores".into());
    }
    // `none`, the last target, keeps a tie.
    let none = (listed.len(), scores[listed.len()]);
    let (best, p) =
        scores
            .iter()
            .copied()
            .enumerate()
            .fold(none, |top, next| if next.1 > top.1 { next } else { top });
    Ok((candidates.get(best).copied(), p))
}

/// Read a screen in rounds of [`PER_ROUND`]; the winners of a large screen
/// meet in one more round. Returns the pick, its probability and the list to
/// read it from again: the page it was on with the other pages' winners, in
/// an order that moves the pick.
fn read(
    scorer: &mut dyn Scorer,
    elements: &[Element],
    task: &str,
    rounds: &mut usize,
) -> Result<(Option<usize>, f64, Vec<usize>), String> {
    let all: Vec<usize> = (0..elements.len()).collect();
    let mut order = all.clone();
    loop {
        let mut winners = Vec::new();
        let mut last = (None, 1.0);
        for candidates in order.chunks(PER_ROUND) {
            *rounds += 1;
            last = round(scorer, elements, candidates, task)?;
            winners.extend(last.0);
        }
        if order.len() <= PER_ROUND || winners.is_empty() {
            let (pick, p) = last;
            let mut again = pick.map_or(Vec::new(), |pick| {
                all.chunks(PER_ROUND)
                    .nth(pick / PER_ROUND)
                    .unwrap_or_default()
                    .to_vec()
            });
            let rivals: Vec<usize> = order
                .iter()
                .copied()
                .filter(|index| !again.contains(index))
                .collect();
            if all.len() > PER_ROUND {
                again.retain(|index| Some(*index) != pick);
                again.truncate(PER_ROUND.saturating_sub(rivals.len() + 1));
                again.extend(pick);
                again.extend(rivals);
                again.truncate(PER_ROUND);
            }
            return Ok((pick, p, reordered(again, &order, pick)));
        }
        order = winners;
    }
}

/// A fixed permutation: the same screen is shuffled the same way every time.
fn shuffled(mut order: Vec<usize>) -> Vec<usize> {
    let mut state = order.len() as u64;
    for index in (1..order.len()).rev() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        order.swap(index, ((z ^ (z >> 31)) % (index as u64 + 1)) as usize);
    }
    order
}

/// `again` shuffled, with `pick` at another place than it had in `first`,
/// counted from the top and from the bottom: a model that answers by place
/// then names another row.
fn reordered(again: Vec<usize>, first: &[usize], pick: Option<usize>) -> Vec<usize> {
    let mut again = shuffled(again);
    let place = |list: &[usize]| list.iter().position(|index| Some(*index) == pick);
    if let (Some(now), Some(before)) = (place(&again), place(first)) {
        let length = again.len();
        let free = (0..length)
            .map(|step| (now + step) % length)
            .find(|&at| at != before && length - at != first.len() - before);
        again.swap(now, free.unwrap_or(now));
    }
    again
}

/// Pick the element for `task`, then read it again from a shuffled list: an
/// answer that depends on the order of the list is not one. `None` is not
/// read again, because it only hands the request back.
pub fn choose(scorer: &mut dyn Scorer, elements: &[Element], task: &str) -> Result<Choice, String> {
    let started = Instant::now();
    let mut rounds = 0;
    let (index, mut confidence, again) = read(scorer, elements, task, &mut rounds)?;
    let mut agreed = true;
    if let Some(index) = index {
        rounds += 1;
        let (second, p) = round(scorer, elements, &again, task)?;
        // Rows with the same role and label are one choice to the model.
        agreed = second.is_some_and(|second| elements[second] == elements[index]);
        confidence = confidence.min(p);
    }
    Ok(Choice {
        index,
        confidence,
        agreed,
        rounds,
        model_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(role: &str, label: &str) -> Element {
        Element {
            role: role.into(),
            label: label.into(),
        }
    }

    /// Answers with the row whose label is the task, else `none`.
    struct ByLabel;
    impl Scorer for ByLabel {
        fn score(
            &mut self,
            screen: &str,
            task: &str,
            targets: &[&str],
        ) -> Result<Vec<f64>, String> {
            let wanted = format!("\"{}\"", task.split("<turn|>").next().unwrap());
            let row = screen
                .lines()
                .find(|line| line.ends_with(&wanted))
                .and_then(|line| line.split(' ').next())
                .unwrap_or("none");
            Ok(targets
                .iter()
                .map(|t| if *t == row { 0.97 } else { 0.0 })
                .collect())
        }
    }

    /// Always the row at one place, whatever is on it: from the top, or from
    /// the bottom when negative.
    struct ByPlace(isize);
    impl Scorer for ByPlace {
        fn score(&mut self, _: &str, _: &str, targets: &[&str]) -> Result<Vec<f64>, String> {
            let rows = targets.len() as isize - 1;
            let place = if self.0 < 0 { rows + self.0 } else { self.0 };
            Ok((0..=rows)
                .map(|i| if i == place { 1.0 } else { 0.0 })
                .collect())
        }
    }

    /// The same score for every target.
    struct Flat(f64);
    impl Scorer for Flat {
        fn score(&mut self, _: &str, _: &str, targets: &[&str]) -> Result<Vec<f64>, String> {
            Ok(vec![self.0; targets.len()])
        }
    }

    #[test]
    fn prompts_are_the_ones_the_weights_were_trained_on() {
        let elements = [
            element("AXButton", "New Folder"),
            element("AXTextField", "Search"),
        ];
        let listed: Vec<&Element> = elements.iter().collect();
        assert_eq!(
            screen_prompt(&listed) + &task_prompt("make a folder"),
            "<|turn>system\nYou pick the UI element for the next step of a task. Elements of the frontmost screen, one per line as id role \"label\":\nA AXButton \"New Folder\"\nB AXTextField \"Search\"\nIf no listed element fits the task, answer none.\nReply with only the element id (a single letter), or none.<turn|>\n<|turn>user\nmake a folder<turn|>\n<|turn>model\n"
        );
        assert_eq!((id(0), id(26), id(39), id(50)), ("A", "a", "o", "z"));
    }

    #[test]
    fn finds_an_element_on_every_page_of_a_large_screen() {
        let elements: Vec<Element> = (0..PER_ROUND * 3 + 7)
            .map(|i| element("AXButton", &format!("Row {i}")))
            .collect();
        for index in [0, PER_ROUND - 1, PER_ROUND, elements.len() - 1] {
            let choice = choose(&mut ByLabel, &elements, &format!("Row {index}")).unwrap();
            assert_eq!((choice.index, choice.agreed), (Some(index), true));
        }
    }

    #[test]
    fn nothing_that_fits_is_none() {
        let elements: Vec<Element> = (0..PER_ROUND + 1)
            .map(|i| element("AXButton", &format!("Row {i}")))
            .collect();
        let choice = choose(&mut ByLabel, &elements, "Send").unwrap();
        assert_eq!((choice.index, choice.agreed), (None, true));
    }

    #[test]
    fn an_answer_by_place_never_agrees() {
        for count in 2..=PER_ROUND * 2 + 5 {
            let elements: Vec<Element> = (0..count)
                .map(|i| element("AXButton", &format!("Row {i}")))
                .collect();
            for place in -3..PER_ROUND as isize {
                let choice = choose(&mut ByPlace(place), &elements, "Row 3").unwrap();
                assert!(
                    choice.index.is_none() || !choice.agreed,
                    "{count} rows, place {place}: {choice:?}"
                );
            }
        }
    }

    #[test]
    fn a_tie_is_none_and_a_broken_score_is_an_error() {
        let elements = [element("AXButton", "Save"), element("AXButton", "Send")];
        assert_eq!(
            choose(&mut Flat(0.3), &elements, "Save").unwrap().index,
            None
        );
        assert!(choose(&mut Flat(f64::NAN), &elements, "Save").is_err());
    }
}
