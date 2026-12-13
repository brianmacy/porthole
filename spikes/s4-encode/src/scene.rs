//! Pictures of a developer's screen. Each step of a scene is one change.

use std::error::Error;

use crate::{
    config::Scene,
    image::{Image, Rect},
    text::{self, CELL, DARK, LIGHT, LINE},
};

/// Extra height of the drawn text, for scrolling.
const SCROLL_RANGE: usize = 100 * LINE;
/// Pixels per frame.
const SCROLL: usize = 24;
const DRAG: usize = 12;
/// The lines that are typed.
const TYPED: std::ops::Range<usize> = 12..18;
const CARET: [u8; 4] = [0xae, 0xaf, 0xad, 0xff];
const MENU: (usize, usize) = (560, 800);

pub struct Screen {
    size: (usize, usize),
    document: Image,
    menu: Image,
    window: Image,
    /// Line and column of every character in the typed lines.
    typed: Vec<(usize, usize)>,
}

impl Screen {
    pub fn draw(size: (usize, usize), source: &str) -> Result<Self, Box<dyn Error>> {
        let (width, height) = size;
        let lines: Vec<&str> = source.lines().collect();
        let repeated: Vec<&str> = lines
            .iter()
            .copied()
            .cycle()
            .take((height + SCROLL_RANGE) / LINE)
            .collect();
        let later: Vec<&str> = repeated.iter().copied().skip(40).collect();
        let columns = width / CELL - 1;
        let typed: Vec<_> = TYPED
            .flat_map(|line| {
                let letters = repeated[line].chars().enumerate().take(columns);
                letters
                    .filter(|(_, c)| !c.is_whitespace())
                    .map(move |(column, _)| (line, column))
            })
            .collect();
        if typed.is_empty() {
            return Err("the text has no characters in the typed lines".into());
        }
        Ok(Self {
            size,
            document: text::draw((width, height + SCROLL_RANGE), &repeated, &DARK)?,
            menu: text::draw(MENU, &later, &LIGHT)?,
            window: text::draw((width / 2, height / 2), &later, &LIGHT)?,
            typed,
        })
    }

    /// Draws one step of `scene` over the whole `frame`.
    pub fn compose(&self, scene: Scene, step: usize, frame: &mut Image) {
        let (width, height) = self.size;
        let offset = match scene {
            Scene::Scroll => back_and_forth(step * SCROLL, SCROLL_RANGE),
            Scene::Switch if !step.is_multiple_of(2) => SCROLL_RANGE,
            _ => 0,
        };
        let visible = Rect {
            x: 0,
            y: offset,
            width,
            height,
        };
        frame.copy(&self.document, visible, (0, 0));
        match scene {
            Scene::Typing => self.type_until(step % self.typed.len(), frame),
            Scene::Cursor if step.is_multiple_of(2) => frame.fill(caret(self.typed[0]), CARET),
            Scene::Menu if !step.is_multiple_of(2) => {
                frame.copy(&self.menu, whole(&self.menu), (width / 4, height / 8));
            }
            Scene::Drag => {
                let x = back_and_forth(step * DRAG, width - self.window.width);
                let y = back_and_forth(step * DRAG / 2, height - self.window.height);
                frame.copy(&self.window, whole(&self.window), (x, y));
            }
            _ => {}
        }
    }

    /// Hides everything after the last typed character and puts the text cursor there.
    fn type_until(&self, last: usize, frame: &mut Image) {
        let (line, column) = self.typed[last];
        let from = (column + 1) * CELL;
        for (line, from) in (line..TYPED.end).zip(std::iter::once(from).chain(std::iter::repeat(0)))
        {
            let rest = Rect {
                x: from,
                y: line * LINE,
                width: frame.width - from,
                height: LINE,
            };
            frame.fill(rest, DARK.background);
        }
        frame.fill(caret((line, column + 1)), CARET);
    }
}

fn caret((line, column): (usize, usize)) -> Rect {
    Rect {
        x: column * CELL,
        y: line * LINE,
        width: 4,
        height: LINE,
    }
}

fn whole(image: &Image) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: image.width,
        height: image.height,
    }
}

/// Turns a growing distance into one that returns at `end` and at 0.
fn back_and_forth(distance: usize, end: usize) -> usize {
    let position = distance % (2 * end);
    position.min(2 * end - position)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Scene; 6] = [
        Scene::Typing,
        Scene::Cursor,
        Scene::Menu,
        Scene::Switch,
        Scene::Scroll,
        Scene::Drag,
    ];

    #[test]
    fn every_step_changes_the_picture() {
        let size = (1280, 1080);
        let screen = Screen::draw(size, include_str!("scene.rs")).unwrap();
        let mut frames = [0, 1].map(|_| Image::new(size.0, size.1));
        for scene in ALL {
            let mut most = 0;
            screen.compose(scene, 0, &mut frames[0]);
            for step in 1..20 {
                screen.compose(scene, step, &mut frames[step % 2]);
                let changed = frames[0].changed_tiles(&frames[1]).len();
                assert!(changed > 0, "{scene:?} {step}");
                most = most.max(changed);
            }
            let small = matches!(scene, Scene::Typing | Scene::Cursor);
            assert_eq!(most < 20, small, "{scene:?} changed {most} tiles");
        }
    }

    #[test]
    fn positions_stay_in_range() {
        let positions = [0, 3, 5, 7, 10, 12].map(|d| back_and_forth(d, 5));
        assert_eq!(positions, [0, 3, 5, 3, 0, 2]);
    }
}
