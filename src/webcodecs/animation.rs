// Skia's notice, for `SkiaFrames`, a rewrite of code in its src/codec/SkCodec.cpp:
// Copyright 2015 Google Inc.
// Use of this source code is governed by a BSD-style license that can be found in
// licenses/skia-LICENSE.txt.

//! How the frames of an animation are drawn on one another: what GIF, APNG and WebP share

/// Rect with exclusive right and bottom edges
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rect {
  pub(crate) x0: u32,
  pub(crate) y0: u32,
  pub(crate) x1: u32,
  pub(crate) y1: u32,
}

impl Rect {
  pub(crate) fn new(width: u32, height: u32) -> Self {
    Self {
      x0: 0,
      y0: 0,
      x1: width,
      y1: height,
    }
  }

  fn is_empty(self) -> bool {
    self.x0 >= self.x1 || self.y0 >= self.y1
  }

  /// The part on the screen, or an empty rect (Skia's frame_rect_on_screen)
  pub(crate) fn on(self, screen: Rect) -> Rect {
    let rect = Rect {
      x0: self.x0.max(screen.x0),
      y0: self.y0.max(screen.y0),
      x1: self.x1.min(screen.x1),
      y1: self.y1.min(screen.y1),
    };
    if rect.is_empty() {
      Rect::default()
    } else {
      rect
    }
  }

  /// SkIRect::contains: false when either rect is empty
  pub(crate) fn contains(self, r: Rect) -> bool {
    !r.is_empty()
      && !self.is_empty()
      && self.x0 <= r.x0
      && self.y0 <= r.y0
      && self.x1 >= r.x1
      && self.y1 >= r.y1
  }

  /// The smallest rect that contains both, or an empty one when either is empty: another rect
  /// contains it exactly when it contains both
  fn join(self, r: Rect) -> Rect {
    if self.is_empty() || r.is_empty() {
      return Rect::default();
    }
    Rect {
      x0: self.x0.min(r.x0),
      y0: self.y0.min(r.y0),
      x1: self.x1.max(r.x1),
      y1: self.y1.max(r.y1),
    }
  }

  pub(crate) fn width(self) -> u32 {
    self.x1 - self.x0
  }

  pub(crate) fn height(self) -> u32 {
    self.y1 - self.y0
  }
}

/// BGRA rows, `stride` bytes apart
#[derive(Clone, Copy)]
pub(crate) struct Rows<'a> {
  pub(crate) pixels: &'a [u8],
  pub(crate) stride: usize,
}

/// What a frame does to the canvas once it has been shown
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dispose {
  Keep,
  /// Its rect becomes transparent
  Background,
  /// The canvas becomes what it was before the frame, so no frame is drawn on this one
  Previous,
}

/// What a frame is drawn on
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameLink {
  /// Chrome labels the frame BGRA when true, BGRX when false
  pub(crate) has_alpha: bool,
  /// The frame this one is drawn on, None for a clear canvas
  pub(crate) required: Option<usize>,
  /// The last frame before this one that others can be drawn on. When it comes after the
  /// required frame, this one can start from it too, with the same pixels (Blink
  /// SkiaImageDecoderBase::Decode).
  pub(crate) latest: Option<usize>,
  /// The rect of this frame to clear on the canvas of a frame that requires it
  pub(crate) cleared: Option<Rect>,
}

/// Skia's SkFrameHolder::setAlphaAndRequiredFrame (src/codec/SkCodec.cpp) for the frames of a GIF
/// or a PNG, in order. Skia walks back from each frame over the ones that it covers, which takes
/// n^2 steps for some files of n frames. The walk here takes O(log n) steps for a frame.
pub(crate) struct SkiaFrames {
  screen: Rect,
  links: Vec<FrameLink>,
  /// The last frame so far that is not `Dispose::Previous`
  latest: Option<usize>,
  /// Node i + 1 is frame i, and its parent the frame it requires. Node 0 is the clear canvas.
  nodes: Vec<Node>,
}

struct Node {
  rect: Rect,
  parent: u32,
  depth: u32,
  /// An ancestor further up (Myers' skew-binary jump pointers)
  jump: u32,
  /// The join of the rects from here up to `jump`, without that one
  passed: Rect,
}

impl SkiaFrames {
  pub(crate) fn new(width: u32, height: u32) -> Self {
    Self {
      screen: Rect::new(width, height),
      links: Vec::new(),
      latest: None,
      nodes: vec![Node {
        rect: Rect::default(),
        parent: 0,
        depth: 0,
        jump: 0,
        passed: Rect::default(),
      }],
    }
  }

  /// Add a frame: its rect as stored, what it does to the canvas, whether Skia takes it to have
  /// alpha (reportsAlpha), and whether it blends over what is below it
  pub(crate) fn push(&mut self, rect: Rect, dispose: Dispose, alpha: bool, blend: bool) {
    let rect = rect.on(self.screen);
    let (has_alpha, required) = self.alpha_and_required(rect, alpha, blend);
    self.nodes.push(self.node(rect, required));
    self.links.push(FrameLink {
      has_alpha,
      required,
      latest: self.latest,
      cleared: (dispose == Dispose::Background).then_some(rect),
    });
    if dispose != Dispose::Previous {
      self.latest = Some(self.links.len() - 1);
    }
  }

  pub(crate) fn into_links(self) -> Vec<FrameLink> {
    self.links
  }

  /// The branch names are Skia's
  fn alpha_and_required(&self, rect: Rect, alpha: bool, blend: bool) -> (bool, Option<usize>) {
    // IND1: the first frame
    if self.links.is_empty() {
      return (alpha || rect != self.screen, None);
    }
    // IND2: it covers the screen
    if (!alpha || !blend) && rect == self.screen {
      return (alpha, None);
    }
    // IND3: every frame before it restores the previous canvas
    let Some(prev) = self.latest else {
      return (true, None);
    };
    let link = &self.links[prev];
    // IND4: the frame before it clears all there is
    if let Some(cleared) = link.cleared
      && (cleared == self.screen || link.required.is_none())
    {
      return (true, None);
    }
    // DEP5
    if alpha && blend {
      return (link.has_alpha || link.cleared.is_some(), Some(prev));
    }
    // IND6: it covers every frame back to an independent one
    let Some(prev) = self.first_not_covered(prev, rect) else {
      return (true, None);
    };
    // DEP7
    let link = &self.links[prev];
    let has_alpha = link.cleared.is_some() || link.has_alpha || (alpha && !blend);
    (has_alpha, Some(prev))
  }

  /// The first frame that `rect` does not contain, from frame `from` over the frames that each
  /// one requires
  fn first_not_covered(&self, from: usize, rect: Rect) -> Option<usize> {
    let mut at = from + 1;
    while at > 0 {
      let node = &self.nodes[at];
      steps(1);
      if rect.contains(node.passed) {
        at = node.jump as usize;
      } else if rect.contains(node.rect) {
        at = node.parent as usize;
      } else {
        break;
      }
    }
    at.checked_sub(1)
  }

  fn node(&self, rect: Rect, required: Option<usize>) -> Node {
    let parent = required.map_or(0, |i| i + 1);
    let up = &self.nodes[parent];
    let jump = &self.nodes[up.jump as usize];
    let further = &self.nodes[jump.jump as usize];
    // two jumps of the same length become one
    let (to, passed) = if parent > 0 && up.depth - jump.depth == jump.depth - further.depth {
      (jump.jump, rect.join(up.passed).join(jump.passed))
    } else {
      (parent as u32, rect)
    };
    Node {
      rect,
      parent: parent as u32,
      depth: up.depth + 1,
      jump: to,
      passed,
    }
  }
}

#[cfg(test)]
thread_local! {
  /// Counted by `steps`
  static STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn steps(n: u64) {
  STEPS.set(STEPS.get() + n);
}

#[cfg(not(test))]
fn steps(_: u64) {}

#[cfg(test)]
mod tests {
  use super::{Dispose, Rect, STEPS, SkiaFrames};

  #[derive(Clone, Copy, Debug)]
  struct Frame {
    rect: Rect,
    dispose: Dispose,
    alpha: bool,
    blend: bool,
  }

  /// The rule as Skia writes it
  fn skia(frames: &[Frame], done: &[(bool, Option<usize>)], screen: Rect) -> (bool, Option<usize>) {
    let i = done.len();
    let frame = &frames[i];
    let rect = frame.rect.on(screen);
    if i == 0 {
      return (frame.alpha || rect != screen, None);
    }
    if (!frame.alpha || !frame.blend) && rect == screen {
      return (frame.alpha, None);
    }
    let mut prev = i - 1;
    while frames[prev].dispose == Dispose::Previous {
      if prev == 0 {
        return (true, None);
      }
      prev -= 1;
    }
    let clear_prev = frames[prev].dispose == Dispose::Background;
    let mut prev_rect = frames[prev].rect.on(screen);
    if clear_prev && (prev_rect == screen || done[prev].1.is_none()) {
      return (true, None);
    }
    if frame.alpha && frame.blend {
      return (done[prev].0 || clear_prev, Some(prev));
    }
    while rect.contains(prev_rect) {
      let Some(required) = done[prev].1 else {
        return (true, None);
      };
      prev = required;
      prev_rect = frames[prev].rect.on(screen);
    }
    if frames[prev].dispose == Dispose::Background {
      return (true, Some(prev));
    }
    (done[prev].0 || (frame.alpha && !frame.blend), Some(prev))
  }

  fn links(frames: &[Frame], width: u32, height: u32) -> SkiaFrames {
    let mut skia = SkiaFrames::new(width, height);
    for f in frames {
      skia.push(f.rect, f.dispose, f.alpha, f.blend);
    }
    skia
  }

  #[test]
  fn random_animations_get_skias_frames() {
    let mut seed = 0x2545_f491_u32;
    let mut random = |n: u32| {
      seed ^= seed << 13;
      seed ^= seed >> 17;
      seed ^= seed << 5;
      seed % n
    };
    for round in 0..400 {
      // small sides give many rects that contain each other; an edge can pass the screen
      let side = 2 + random(9);
      let frames: Vec<Frame> = (0..1 + random(120))
        .map(|_| {
          let (x0, y0) = (random(side), random(side));
          // most rounds have few empty rects
          let least = u32::from(round % 7 != 0);
          Frame {
            rect: Rect {
              x0,
              y0,
              x1: x0 + least + random(side),
              y1: y0 + least + random(side),
            },
            dispose: match random(6) {
              0 => Dispose::Background,
              1 => Dispose::Previous,
              _ => Dispose::Keep,
            },
            alpha: random(3) == 0,
            blend: random(4) != 0,
          }
        })
        .collect();
      let mut expected = Vec::new();
      for _ in &frames {
        let next = skia(&frames, &expected, Rect::new(side, side));
        expected.push(next);
      }
      let got: Vec<_> = links(&frames, side, side)
        .into_links()
        .iter()
        .map(|link| (link.has_alpha, link.required))
        .collect();
      assert_eq!(got, expected, "round {round}");
    }
  }

  #[test]
  fn frames_that_cover_a_long_chain_take_few_steps() {
    // a chain of frames that one pixel keeps apart, then frames that cover all but the first
    const N: u32 = 20_000;
    let part = |x0, x1| Frame {
      rect: Rect {
        x0,
        y0: 0,
        x1,
        y1: 1,
      },
      dispose: Dispose::Keep,
      alpha: false,
      blend: true,
    };
    let chain = (0..N).map(|i| part(2 * i, 2 * i + 1));
    let covering = (0..N).map(|_| Frame {
      // no frame is drawn on it, so each one walks the whole chain
      dispose: Dispose::Previous,
      ..part(1, 2 * N)
    });
    let frames: Vec<Frame> = chain.chain(covering).collect();
    let before = STEPS.get();
    let skia = links(&frames, 2 * N, 1);
    assert_eq!(skia.links[2 * N as usize - 1].required, Some(0));
    // about 3 log2(n) for each
    let steps = STEPS.get() - before;
    assert!(steps < u64::from(2 * N) * 48, "{steps} steps");
  }
}
