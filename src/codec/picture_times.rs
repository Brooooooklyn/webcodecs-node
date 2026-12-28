//! What the timestamps of the first pictures say of a video whose file leaves out how long they last

use crate::ffi::{AV_NOPTS_VALUE, AVRational};

/// With so many pictures at an even distance, it is that of the whole video
const FEW_PICTURES: usize = 4;

/// The most pictures that are decoded before one that is shown earlier, in any codec
pub const MOST_REORDERED: usize = 16;

/// So many are enough, however they are reordered
pub const ENOUGH_PICTURES: usize = FEW_PICTURES + MOST_REORDERED;

/// More would take long to compare
const MANY_PICTURES: usize = 1000;

/// The timestamps of the first pictures of a video
pub struct PictureTimes {
  /// In the order in which they are shown
  times: Vec<i64>,
  /// So many of them have no others in between that are decoded later
  complete: usize,
  /// Whether they are decoded in this order
  is_in_order: bool,
}

impl PictureTimes {
  /// `decoded` are the timestamps in decode order, `reordered` is how many pictures can be decoded
  /// before one that is shown earlier. It is `None` for a whole video, after which no picture comes.
  ///
  /// Without a result, the timestamps are not those of pictures: some have none, or they jump back.
  pub fn new(decoded: &[i64], reordered: Option<usize>) -> Option<Self> {
    let is_whole = reordered.is_none() && decoded.len() <= MANY_PICTURES;
    let decoded = &decoded[..decoded.len().min(MANY_PICTURES)];
    let shown_later =
      |(i, time): (usize, &i64)| decoded[..i].iter().filter(|other| *other > time).count();
    let found = decoded.iter().enumerate().map(shown_later).max()?;
    if found > MOST_REORDERED || decoded.contains(&AV_NOPTS_VALUE) {
      return None;
    }
    // A picture that is decoded later is shown before so many of them at most. After a whole video none
    // comes: whether its end is cut off or a picture was shown for longer cannot be told.
    let open = match is_whole {
      true => 0,
      false => found.max(reordered.unwrap_or(MOST_REORDERED)),
    };
    let mut times = decoded.to_vec();
    times.sort_unstable();
    Some(Self {
      complete: times.len().saturating_sub(open),
      is_in_order: found == 0,
      times,
    })
  }

  fn distances(&self) -> impl Iterator<Item = i64> {
    let pairs = self.times.array_windows();
    pairs.map(|[time, next]| next.saturating_sub(*time))
  }

  /// How long each picture lasts, if they come at an even rate. With only a few of them, it has to be
  /// `expected`.
  pub fn even_duration(&self, expected: Option<f64>) -> Option<i64> {
    let duration = if self.complete >= FEW_PICTURES {
      let time = self.times[self.complete - 1].saturating_sub(self.times[0]);
      time as f64 / (self.complete - 1) as f64
    } else {
      expected?
    };
    // Timestamps are rounded
    let most = (duration / 8.0).max(1.0);
    let last = self.times.len().saturating_sub(2);
    let mut missing = 0.0;
    let is_even = |(i, distance): (usize, i64)| {
      let distance = distance as f64;
      // Others can come in between. Before the first one that does, only the last picture is early.
      let between = match i + 1 >= self.complete && (i == last || !self.is_in_order) {
        true => ((distance / duration).round() - 1.0).max(0.0),
        false => 0.0,
      };
      missing += between;
      missing <= MOST_REORDERED as f64 && (distance - (1.0 + between) * duration).abs() <= most
    };
    let is_even = self.times.len() > 1 && self.distances().enumerate().all(is_even);
    (is_even && duration >= 0.5).then(|| duration.round() as i64)
  }

  /// The rate at which most of the pictures come, whatever pauses are between them. For only a few of
  /// them, it follows from the durations that the file has.
  pub fn usual_rate(&self, durations: Vec<i64>, time_base: AVRational) -> Option<AVRational> {
    let distances: Vec<_> = self.distances().take(self.complete.max(1) - 1).collect();
    let mut lengths = match distances.len() + 1 >= FEW_PICTURES {
      true => distances,
      false => durations,
    };
    lengths.retain(|length| *length > 0);
    lengths.sort_unstable();
    let longest = lengths.get(lengths.len() / 2)?.saturating_mul(2);
    let usual = lengths.iter().take_while(|length| **length <= longest);
    let (count, time) = usual.fold((0, 0), |(count, time): (i64, i64), length| {
      (count + 1, time.saturating_add(*length))
    });
    // As they are rounded, the time can be a unit longer. The next pauses can hide one more.
    let rounded = 1 + lengths.len() as i64 - count;
    let units = time.saturating_add(rounded);
    let per_unit = i64::from(time_base.den).saturating_mul(count);
    Some(AVRational::reduce(
      per_unit,
      units.saturating_mul(time_base.num.into()),
    ))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const MILLISECONDS: AVRational = AVRational { num: 1, den: 1000 };

  fn even_duration(
    decoded: &[i64],
    reordered: Option<usize>,
    expected: Option<f64>,
  ) -> Option<i64> {
    PictureTimes::new(decoded, reordered)?.even_duration(expected)
  }

  fn at_distances(distances: &[i64]) -> Vec<i64> {
    let sums = distances.iter().scan(0, |time, distance| {
      *time += distance;
      Some(*time)
    });
    std::iter::once(0).chain(sums).collect()
  }

  #[test]
  fn a_few_pictures_have_to_come_as_expected() {
    for (times, is_even) in [
      (&[0, 40, 80][..], true),
      // Rounded to units
      (&[0, 42, 83], true),
      (&[0, 40, 120], false),
      (&[0, 1000, 2000], false),
      (&[], false),
      (&[0], false),
      (&[0, 160], false),
      (&[i64::MIN + 1, i64::MAX], false),
      (&[0, AV_NOPTS_VALUE, 40], false),
    ] {
      let expected = is_even.then_some(40);
      assert_eq!(
        even_duration(times, Some(0), Some(40.0)),
        expected,
        "{times:?}"
      );
      assert_eq!(
        even_duration(times, None, Some(40.0)),
        expected,
        "{times:?}"
      );
      assert_eq!(even_duration(times, Some(0), None), None);
    }
    // Between these, others can still come
    assert_eq!(even_duration(&[0, 160], Some(1), Some(40.0)), Some(40));
    assert_eq!(even_duration(&[0, 170], Some(1), Some(40.0)), None);
  }

  #[test]
  fn enough_pictures_come_at_any_even_rate() {
    let times = |distance: f64| Vec::from_iter((0..8).map(|i| (f64::from(i) * distance) as i64));
    for expected in [None, Some(40.0)] {
      for (times, reordered, found) in [
        (times(100.0), Some(0), Some(100)),
        (times(1001.0 / 30.0), Some(0), Some(33)),
        (times(1001.0 / 30.0), None, Some(33)),
        (times(0.0), Some(0), None),
        (vec![i64::MIN + 1, 0, 0, 0, 0, i64::MAX], Some(0), None),
        // The last ones come later
        (at_distances(&[40, 40, 40, 80]), Some(0), None),
        (at_distances(&[40, 40, 40, 80]), None, None),
        (at_distances(&[40, 40, 40, 80]), Some(1), Some(40)),
        (at_distances(&[40, 40, 40, 90]), Some(1), None),
        // A jump back
        (
          [
            Vec::from_iter((250..270).map(|i| i * 40)),
            Vec::from_iter((0..60).map(|i| i * 100)),
          ]
          .concat(),
          Some(2),
          None,
        ),
      ] {
        assert_eq!(
          even_duration(&times, reordered, expected),
          found,
          "{times:?}"
        );
      }
    }
  }

  #[test]
  fn pictures_that_come_in_order_have_no_gaps() {
    let gaps = [5, 2, 1, 6, 8, 1, 4, 3, 1, 1, 2, 7, 1, 4, 2, 1].map(|count| count * 40);
    let times = at_distances(&[&[40; 4], &gaps[..]].concat());
    for count in 6..=times.len() {
      let is_even = count == 6;
      let found = even_duration(&times[..count], Some(MOST_REORDERED), Some(40.0));
      assert_eq!(found, is_even.then_some(40), "{count}");
    }
    // One came late, but so many cannot be missing
    let mut times = at_distances(&[&[40; 4], &gaps[..]].concat());
    times.swap(1, 2);
    assert_eq!(even_duration(&times, Some(MOST_REORDERED), None), None);
  }

  #[test]
  fn reordered_pictures_are_even_wherever_the_reading_ends() {
    // Without reordering at first, then groups of 8 in a pyramid of three levels
    let pyramid = [8, 4, 2, 1, 3, 6, 5, 7];
    let groups = (0..5).flat_map(|group| pyramid.map(|i| 10 + group * 8 + i));
    let decoded: Vec<i64> = (0..=10).chain(groups).map(|i| i * 40).collect();
    for count in 8..=decoded.len() {
      for reordered in [3, MOST_REORDERED] {
        let known = count >= reordered + FEW_PICTURES;
        let found = even_duration(&decoded[..count], Some(reordered), None);
        assert_eq!(found, known.then_some(40), "{count} {reordered}");
      }
    }
  }

  #[test]
  fn the_usual_rate_leaves_pauses_out() {
    let rate = |times: &[i64], durations: &[i64]| {
      let rate = PictureTimes::new(times, Some(0))?.usual_rate(durations.to_vec(), MILLISECONDS)?;
      Some(f64::from(rate.num) / f64::from(rate.den))
    };
    let at_60 = |from: i64| Vec::from_iter((0..24).map(|i| from + (f64::from(i) / 0.06) as i64));
    for times in [
      at_60(0),
      [vec![0], at_60(2000)].concat(),
      [at_60(0), at_60(5000)].concat(),
    ] {
      let rate = rate(&times, &[]).unwrap();
      assert!((59.0..=60.0).contains(&rate), "{rate} {times:?}");
    }
    // Only the file can tell for a few
    assert_eq!(rate(&[0, 17, 33], &[]), None);
    let of_file = rate(&[0, 17, 33], &[17, 16, 17]).unwrap();
    assert!((58.0..=60.0).contains(&of_file), "{of_file}");
    assert_eq!(rate(&[0; 9], &[]), None);
    assert_eq!(rate(&[], &[40]), None);
  }
}
