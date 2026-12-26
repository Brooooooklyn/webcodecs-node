//! A reader for the AVIF boxes that Chrome's AVIF decoder (CrabbyAvif) uses to choose
//! what to decode: the primary item or a track, the tiles of a grid, the alpha auxiliary image,
//! 'prem', and the bytes and durations of every AV1 sample.
//!
//! The rules follow CrabbyAvif as Chrome 155 ships it. What it rejects is `AvifError::Rejected`. A file
//! gets to no other reader: FFmpeg's mov demuxer takes gigabytes, or never ends, for some files of a
//! few hundred bytes that Chrome rejects.

use crate::webcodecs::icc::{self, Colors};
use crate::webcodecs::orientation::Orientation;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// CrabbyAvif's limits for the sides and the pixels of an image
const MAX_SIDE: u32 = 32768;
const MAX_PIXELS: u64 = 16384 * 16384;
/// CrabbyAvif's image count limit: 12 hours at 60 frames per second
const MAX_IMAGE_COUNT: usize = 12 * 3600 * 60;
/// The size hint Chrome gives CrabbyAvif while the data streams in (kMaxAvifFileSize, 256 MB).
/// Once all the data is in, it is the data length. See `AvifSamples::past_size_hint`.
pub(crate) const STREAM_SIZE_HINT: u64 = 0x1000_0000;
/// Limit for every list read from the boxes (items, extents, properties, references,
/// tracks). An image has a few dozen entries, or a few for each tile of a grid, which has 65536 at
/// most.
const MAX_ENTRIES: usize = 1 << 18;
/// The auxC / auxi types of an alpha auxiliary image
const ALPHA_URNS: [&[u8]; 2] = [
  b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
  b"urn:mpeg:hevc:2015:auxid:1",
];

/// Why `parse` gives no image
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AvifError {
  /// The bytes end before a box the image needs ('ftyp', 'meta' or 'moov'). With all
  /// the bytes in, the file is cut short and Chrome rejects it.
  Incomplete,
  /// CrabbyAvif fails the metadata: a box is malformed, the image is over its limits, or it is of
  /// a kind that it does not decode
  Rejected,
  /// A track sample ends past the size hint. CrabbyAvif fails the metadata there
  /// (Tile::create_from_track), before it builds the samples after it.
  PastSizeHint,
}

/// What Chrome lists as the tracks of an AVIF file
pub(crate) struct AvifFile {
  /// The primary item, and, when the file has any tracks, the animation. None: Chrome does not
  /// decode it. That fails the file only for the selected one.
  pub images: Vec<Option<AvifImage>>,
  /// The one that is decoded first
  pub selected: usize,
}

/// What Chrome decodes from an AVIF file
pub(crate) struct AvifImage {
  /// The colour image. Its sample count is the frame count.
  pub color: AvifSamples,
  /// The alpha auxiliary image, with as many samples as the colour image
  pub alpha: Option<AvifSamples>,
  /// 'prem': the colour samples are premultiplied by the alpha samples
  pub premultiplied: bool,
  /// The colour item's 'colr' nclx, which Chrome uses over the AV1 sequence header.
  /// A track has none: Chrome ignores the colr of its sample entry.
  pub nclx: Option<Nclx>,
  /// The colours of the ICC profile in the 'colr' of the colour item, or of the track's sample
  /// entry. Chrome uses it over the primaries and the transfer function of the others.
  pub profile: Option<Colors>,
  /// From the 'irot' and 'imir' of the colour item, or of the track's sample entry
  pub orientation: Orientation,
  /// Ticks per second of the sample durations ('mdhd'), 0 for an item
  pub timescale: u32,
  /// How often a track plays after the first time (see `Track::repetition`), 0 for an item
  pub repetition: f64,
}

impl AvifImage {
  /// The samples of the colour image, then those of the alpha image
  pub fn samples(&self) -> impl Iterator<Item = &AvifSamples> {
    std::iter::once(&self.color).chain(&self.alpha)
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Nclx {
  pub primaries: u16,
  pub transfer: u16,
  pub matrix: u16,
  pub full_range: bool,
}

/// The AV1 samples of an item (one, or one for each tile of a grid) or of a track
pub(crate) struct AvifSamples {
  /// The AV1CodecConfigurationRecord ('av1C')
  pub config: Vec<u8>,
  /// 'a1lx': a progressive item
  progressive: bool,
  /// The tiles of the one frame make a picture of this size
  pub grid: Option<Grid>,
  samples: Samples,
}

/// What a 'grid' item holds. The tiles come row by row; the last column and row can stick out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Grid {
  pub rows: usize,
  pub columns: usize,
  pub size: (u32, u32),
  /// What the 'ispe' of the grid says, and that of its first tile
  pub item_size: (u32, u32),
  pub tile_size: (u32, u32),
}

enum Samples {
  /// The tiles of the only frame: one, or those of a grid
  Item(Vec<Extents>),
  Track(Vec<TrackSample>),
}

struct TrackSample {
  offset: u64,
  size: u32,
  /// In timescale ticks
  duration: u32,
}

/// The file byte ranges that together make an item. They can overlap, and be far larger than the
/// data.
struct Extents(Vec<Range<u64>>);

impl Extents {
  /// The sum of the lengths, None when it overflows (CrabbyAvif's checked item.size)
  fn size(&self) -> Option<u64> {
    self.0.iter().try_fold(0u64, |size, extent| {
      size.checked_add(extent.end - extent.start)
    })
  }

  /// See `AvifSamples::arrived`
  fn arrived(&self, len: u64) -> bool {
    self
      .size()
      .is_some_and(|size| size <= STREAM_SIZE_HINT.max(len))
      && self.0.iter().all(|extent| extent.end <= len)
  }

  fn parts<'d>(&self, data: &'d [u8]) -> Option<Vec<&'d [u8]>> {
    self.0.iter().map(|range| slice(data, range)).collect()
  }
}

impl AvifSamples {
  /// How many frames there are
  pub fn len(&self) -> usize {
    match &self.samples {
      Samples::Item(_) => 1,
      Samples::Track(samples) => samples.len(),
    }
  }

  /// Whether this is a progressive item
  pub fn is_progressive(&self) -> bool {
    self.progressive
  }

  /// Whether a missing read is a hard decode error: merging several extents uses read_exact
  /// and fails on truncation, and so does a grid, while a single extent fails only when its first
  /// missing read starts after the data.
  pub fn decode_error_on_truncation(&self, len: usize) -> bool {
    let len = len as u64;
    match &self.samples {
      Samples::Item(tiles) => tiles.iter().any(|tile| {
        !tile.arrived(len)
          && (self.grid.is_some()
            || tile.0.len() > 1
            || tile.0.iter().any(|extent| extent.start > len))
      }),
      Samples::Track(_) => false,
    }
  }

  /// Whether all the bytes of frame `index` are in the first `len` bytes. False for an item (all
  /// its tiles) larger than both `len` and `STREAM_SIZE_HINT`. Chrome rejects it too (see
  /// `past_size_hint`), if it is one tile that is so large.
  pub fn arrived(&self, len: usize, index: usize) -> bool {
    let len = len as u64;
    match &self.samples {
      Samples::Item(tiles) => {
        // The tiles of a small file can share its bytes, and take gigabytes together
        let size = tiles
          .iter()
          .try_fold(0u64, |size, tile| size.checked_add(tile.size()?));
        index == 0
          && size.is_some_and(|size| size <= STREAM_SIZE_HINT.max(len))
          && tiles.iter().all(|tile| tile.arrived(len))
      }
      Samples::Track(samples) => samples
        .get(index)
        .is_some_and(|sample| sample.offset.saturating_add(sample.size.into()) <= len),
    }
  }

  /// The samples that make frame `index`: one, or one for each tile of a grid. Each is its parts in
  /// `data`, in order: the extents of an item or the one range of a track sample. None until all
  /// have `arrived`. The caller copies them once, into the packet (see `Packet::copy_parts_from`).
  pub fn frame<'d>(&self, data: &'d [u8], index: usize) -> Option<Vec<Vec<&'d [u8]>>> {
    if !self.arrived(data.len(), index) {
      return None;
    }
    match &self.samples {
      Samples::Item(tiles) => tiles.iter().map(|tile| tile.parts(data)).collect(),
      Samples::Track(samples) => {
        let sample = samples.get(index)?;
        let range = sample.offset..sample.offset + u64::from(sample.size);
        Some(vec![vec![slice(data, &range)?]])
      }
    }
  }

  /// Whether CrabbyAvif rejects these samples for a size hint of `size_hint` bytes
  /// (Tile::create_from_item, create_from_track): an item larger than it (the sum of its
  /// extents, which can overlap), or a track sample that ends past it. Chrome's size hint is
  /// `STREAM_SIZE_HINT` while the data streams in, then the data length. An item that is not
  /// larger but ends past the data fails to decode instead.
  pub fn past_size_hint(&self, size_hint: u64) -> bool {
    match &self.samples {
      Samples::Item(tiles) => tiles
        .iter()
        .any(|tile| tile.size().is_none_or(|size| size > size_hint)),
      Samples::Track(samples) => samples
        .iter()
        .any(|sample| sample.offset.saturating_add(sample.size.into()) > size_hint),
    }
  }

  /// Whether these are the samples of a track, not of an item
  pub fn is_track(&self) -> bool {
    matches!(self.samples, Samples::Track(_))
  }

  /// The duration of sample `index` in timescale ticks, 0 for an item
  pub fn duration(&self, index: usize) -> u32 {
    match &self.samples {
      Samples::Item(_) => 0,
      Samples::Track(samples) => samples.get(index).map_or(0, |sample| sample.duration),
    }
  }
}

/// Read an AVIF file, or as much of it as has arrived. `prefer_animation` is the
/// ImageDecoderInit option: true selects the track, false the primary item, and
/// unset follows the major brand ('avis' track, 'avif' item, else a track if any).
/// `size_hint` is CrabbyAvif's size hint (see `STREAM_SIZE_HINT`): the track samples are
/// checked against it while they are built.
pub(crate) fn parse(
  data: &[u8],
  prefer_animation: Option<bool>,
  size_hint: u64,
) -> Result<AvifFile, AvifError> {
  let mut file = Reader {
    data,
    pos: 0,
    end: data.len(),
  };
  // The top-level boxes, up to the ones the brands require: 'meta' for 'avif', 'moov'
  // for 'avis'. Later boxes are not read, like in CrabbyAvif.
  let (mut ftyp, mut meta, mut tracks) = (None, None, None);
  let ftyp = loop {
    let start = file.pos;
    let Some((kind, size)) = file.header() else {
      return Err(AvifError::Incomplete);
    };
    // size 0: the box runs to the end of the file
    let end = match size {
      0 => None,
      size => match usize::try_from(size)
        .ok()
        .and_then(|size| start.checked_add(size))
        .filter(|&end| end >= file.pos)
      {
        Some(end) => Some(end),
        None => return Err(AvifError::Rejected),
      },
    };
    if let b"ftyp" | b"meta" | b"moov" | b"mini" = &kind {
      // ftyp comes before the others
      if ftyp.is_none() && &kind != b"ftyp" {
        return Err(AvifError::Rejected);
      }
      let Some(end) = end else {
        return Err(AvifError::Rejected);
      };
      if end > data.len() {
        return Err(AvifError::Incomplete);
      }
      let body = Reader {
        pos: file.pos,
        end,
        ..file
      };
      let parsed = match &kind {
        b"ftyp" => parse_ftyp(body).map(|f| ftyp = Some(f)),
        b"meta" => parse_meta(body).map(|m| meta = Some(m)),
        b"moov" => parse_moov(body).map(|t| tracks = Some(t)),
        // MinimizedImageBox, which Chrome does not read
        _ => None,
      };
      if parsed.is_none() {
        return Err(AvifError::Rejected);
      }
      if let Some(ftyp) =
        ftyp.take_if(|f| (!f.avif || meta.is_some()) && (!f.avis || tracks.is_some()))
      {
        break ftyp;
      }
    }
    match end {
      Some(end) if end < data.len() => file.pos = end,
      _ => return Err(AvifError::Incomplete),
    }
  };
  if meta.as_ref().is_some_and(Meta::too_large)
    || tracks
      .iter()
      .flatten()
      .any(|track: &Track| track.is_video() && too_large(track.width, track.height))
  {
    return Err(AvifError::Rejected);
  }
  let from_tracks = prefer_animation.unwrap_or(match &ftyp.major {
    b"avis" => true,
    b"avif" => false,
    _ => tracks.is_some(),
  });
  let item = match &meta {
    Some(meta) => item_image(meta, data),
    None => Err(AvifError::Rejected),
  };
  let animation = tracks.map(|tracks| track_image(&tracks, size_hint));
  Ok(match animation {
    // Chrome rejects an image without tracks when `prefer_animation` is true. This gives the item.
    None => AvifFile {
      images: vec![Some(item?)],
      selected: 0,
    },
    Some(animation) if from_tracks => AvifFile {
      images: vec![item.ok(), Some(animation?)],
      selected: 1,
    },
    Some(animation) => AvifFile {
      images: vec![Some(item?), animation.ok()],
      selected: 0,
    },
  })
}

fn too_large(width: u32, height: u32) -> bool {
  width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS
}

struct Ftyp {
  major: [u8; 4],
  avif: bool,
  avis: bool,
}

fn parse_ftyp(mut r: Reader) -> Option<Ftyp> {
  let major = r.array()?;
  let minor: [u8; 4] = r.array()?;
  if !r.remaining().is_multiple_of(4) {
    return None;
  }
  let mut ftyp = Ftyp {
    major,
    avif: &major == b"avif",
    avis: &major == b"avis",
  };
  while r.remaining() > 0 {
    match &r.array()? {
      b"avif" => ftyp.avif = true,
      b"avis" => ftyp.avis = true,
      _ => {}
    }
  }
  // major brand 'mif3' with minor version 'avif' needs a 'mini' box
  let mini = &major == b"mif3" && &minor == b"avif";
  (!mini && (ftyp.avif || ftyp.avis)).then_some(ftyp)
}

/// An item property ('ipco' entry) or a box of a sample entry
#[derive(Clone, Copy)]
enum Property<'a> {
  Av1C {
    config: &'a [u8],
    depth: u8,
  },
  Ispe(u32, u32),
  /// Bits per channel, the same for every channel
  Pixi(u8),
  /// auxC (item) or auxi (track) type
  Aux(&'a [u8]),
  Nclx(Nclx),
  /// An ICC profile
  Icc(&'a [u8]),
  /// 'a1lx': a progressive image
  A1lx,
  /// 'irot': quarter turns
  Rotation(u8),
  /// 'imir': the axis
  Mirror(u8),
  /// 'clap', which Chrome does not apply
  CleanAperture(&'a [u8]),
  /// The choice of a layer or an operating point, not used here
  Selector,
  /// Known to CrabbyAvif and not used here
  Ignored,
  /// Unknown to CrabbyAvif: an item with such an essential property is skipped
  Unknown,
}

/// What turns, mirrors and crops an image: the first property of each kind
#[derive(Default, PartialEq, Eq)]
struct Transforms<'a> {
  rotation: Option<u8>,
  mirror: Option<u8>,
  aperture: Option<&'a [u8]>,
}

impl<'a> Transforms<'a> {
  fn of<'p>(properties: impl Iterator<Item = &'p Property<'a>>) -> Self
  where
    'a: 'p,
  {
    let mut first = Self::default();
    for property in properties {
      match *property {
        Property::Rotation(angle) => first.rotation = first.rotation.or(Some(angle)),
        Property::Mirror(axis) => first.mirror = first.mirror.or(Some(axis)),
        Property::CleanAperture(clap) => first.aperture = first.aperture.or(Some(clap)),
        _ => {}
      }
    }
    first
  }

  fn orientation(&self) -> Orientation {
    Orientation::from_avif(self.rotation, self.mirror)
  }
}

fn parse_property<'a>(kind: [u8; 4], mut r: Reader<'a>, track: bool) -> Option<Property<'a>> {
  Some(match &kind {
    b"av1C" => {
      let config = &r.data[r.pos..r.end];
      // marker and version, profile and level, flags, presentation delay
      let [marker, _, flags, delay] = r.array()?;
      // reserved bits, and the delay bits when no delay is present
      if marker != 0x81 || delay & 0xE0 != 0 || (delay & 0x10 == 0 && delay & 0x0F != 0) {
        return None;
      }
      // high_bitdepth 0x40, twelve_bit 0x20
      let depth = match flags & 0x60 {
        0 => 8,
        0x40 => 10,
        _ => 12,
      };
      Property::Av1C { config, depth }
    }
    b"ispe" => {
      if r.full()?.0 != 0 {
        return None;
      }
      Property::Ispe(r.u32()?, r.u32()?)
    }
    b"pixi" => {
      let (version, flags) = r.full()?;
      if version != 0 {
        return None;
      }
      // extended pixi (channel types and subsampling)
      if flags & 1 != 0 {
        return Some(Property::Ignored);
      }
      let channels = r.u8()?;
      let depths = r.bytes(channels.into())?;
      if !(1..=4).contains(&channels) || depths.iter().any(|&d| d != depths[0]) {
        return None;
      }
      Property::Pixi(depths[0])
    }
    b"auxC" if !track => aux_type(r)?,
    b"auxi" if track => aux_type(r)?,
    b"colr" => match &r.array()? {
      b"nclx" => {
        let (primaries, transfer, matrix, range) = (r.u16()?, r.u16()?, r.u16()?, r.u8()?);
        // reserved bits
        if range & 0x7F != 0 {
          return None;
        }
        Property::Nclx(Nclx {
          primaries,
          transfer,
          matrix,
          full_range: range != 0,
        })
      }
      b"rICC" | b"prof" => Property::Icc(r.bytes(r.remaining()).filter(|icc| !icc.is_empty())?),
      _ => Property::Ignored,
    },
    b"a1lx" => Property::A1lx,
    // reserved bits
    b"irot" => Property::Rotation(r.u8().filter(|angle| *angle < 4)?),
    b"imir" => Property::Mirror(r.u8().filter(|axis| *axis < 2)?),
    b"clap" => Property::CleanAperture(r.bytes(32)?),
    b"a1op" => r
      .u8()
      .filter(|point| *point < 32)
      .map(|_| Property::Selector)?,
    b"lsel" => {
      let layer = r.u16().filter(|layer| *layer < 4 || *layer == 0xFFFF);
      layer.map(|_| Property::Selector)?
    }
    b"alpi" | b"pasp" | b"clli" => Property::Ignored,
    _ => Property::Unknown,
  })
}

fn aux_type(mut r: Reader) -> Option<Property> {
  if r.full()?.0 != 0 {
    return None;
  }
  r.c_string().map(Property::Aux)
}

fn parse_properties(mut r: Reader, track: bool) -> Option<Vec<Property>> {
  let mut properties = Vec::new();
  while r.remaining() > 0 {
    let (kind, body) = r.child()?;
    push(&mut properties, parse_property(kind, body, track)?)?;
  }
  Some(properties)
}

#[derive(Default)]
struct Meta<'a> {
  primary: u32,
  /// Item types from 'infe'
  item_types: HashMap<u32, [u8; 4]>,
  locations: HashMap<u32, Location>,
  /// The 'idat' payload
  idat: Option<Range<usize>>,
  properties: Vec<Property<'a>>,
  /// The associations of each item, in the 'ipma' bytes (see `association`), and the size of
  /// one (1 or 2 bytes). They are not copied: 65535 items of 255 associations each would take
  /// 268 MB as lists.
  associations: HashMap<u32, (&'a [u8], usize)>,
  /// (type, from item id, to item id)
  references: Vec<([u8; 4], u32, u32)>,
}

/// An 'iloc' entry
struct Location {
  /// Construction method 1: the extents are in 'idat'
  in_idat: bool,
  extents: Vec<Range<u64>>,
  size: u64,
}

fn parse_meta(mut r: Reader) -> Option<Meta> {
  if r.full()?.0 != 0 {
    return None;
  }
  // the first box is the 'pict' handler
  let (kind, hdlr) = r.child()?;
  if &kind != b"hdlr" || &handler(hdlr)? != b"pict" {
    return None;
  }
  let mut meta = Meta::default();
  let mut seen = vec![kind];
  while r.remaining() > 0 {
    let (kind, mut body) = r.child()?;
    if let b"hdlr" | b"iloc" | b"pitm" | b"iprp" | b"iinf" | b"iref" | b"idat" | b"grpl" = &kind {
      if seen.contains(&kind) {
        return None;
      }
      seen.push(kind);
    }
    match &kind {
      b"pitm" => {
        meta.primary = match body.full()?.0 {
          0 => body.u16()?.into(),
          _ => body.u32()?,
        }
      }
      b"iinf" => parse_iinf(body, &mut meta)?,
      b"iloc" => parse_iloc(body, &mut meta)?,
      b"idat" if body.remaining() > 0 => meta.idat = Some(body.pos..body.end),
      b"idat" => return None,
      b"iprp" => parse_iprp(body, &mut meta)?,
      b"iref" => parse_iref(body, &mut meta)?,
      b"grpl" => parse_grpl(body)?,
      _ => {}
    }
  }
  Some(meta)
}

/// The handler type of an 'hdlr' box
fn handler(mut r: Reader) -> Option<[u8; 4]> {
  r.full()?;
  // pre_defined
  r.skip(4)?;
  r.array()
}

fn parse_iinf(mut r: Reader, meta: &mut Meta) -> Option<()> {
  let count = match r.full()?.0 {
    0 => r.u16()?.into(),
    _ => r.u32()?,
  };
  for _ in 0..count {
    let (kind, mut infe) = r.child()?;
    if &kind != b"infe" {
      return None;
    }
    let id = match infe.full()?.0 {
      2 => infe.u16()?.into(),
      3 => infe.u32()?,
      _ => return None,
    };
    // protection index
    infe.skip(2)?;
    let item_type = infe.array()?;
    // item name
    infe.c_string()?;
    if id == 0 || meta.item_types.len() >= MAX_ENTRIES {
      return None;
    }
    // a later 'infe' replaces an earlier one
    meta.item_types.insert(id, item_type);
  }
  Some(())
}

fn parse_iloc(mut r: Reader, meta: &mut Meta) -> Option<()> {
  let version = r.full()?.0;
  let [sizes, more] = r.array()?;
  let (offset_size, length_size, base_size) = (sizes >> 4, sizes & 0x0F, more >> 4);
  let index_size = if version > 0 { more & 0x0F } else { 0 };
  if version > 2
    || [offset_size, length_size, base_size, index_size]
      .iter()
      .any(|size| ![0, 4, 8].contains(size))
  {
    return None;
  }
  let count = match version {
    2 => r.u32()?,
    _ => r.u16()?.into(),
  };
  let mut extent_count = 0;
  for _ in 0..count {
    let item = match version {
      2 => r.u32()?,
      _ => r.u16()?.into(),
    };
    // 12 reserved bits, then construction method 0 (file) or 1 (idat)
    let method = if version > 0 { r.u16()? } else { 0 };
    // data reference index
    r.skip(2)?;
    let base = r.uint(base_size)?;
    let mut location = Location {
      in_idat: method == 1,
      extents: Vec::new(),
      size: 0,
    };
    for _ in 0..r.u16()? {
      extent_count += 1;
      r.skip(index_size.into())?;
      let start = base.checked_add(r.uint(offset_size)?)?;
      let length = r.uint(length_size)?;
      location.extents.push(start..start.checked_add(length)?);
      location.size = location.size.checked_add(length)?;
    }
    if item == 0 || method > 1 || extent_count > MAX_ENTRIES || meta.locations.len() >= MAX_ENTRIES
    {
      return None;
    }
    // Chrome rejects several entries for one item
    if meta.locations.insert(item, location).is_some() {
      return None;
    }
  }
  Some(())
}

fn parse_iprp<'a>(mut r: Reader<'a>, meta: &mut Meta<'a>) -> Option<()> {
  // 'ipco' first, then 'ipma' boxes
  let (kind, ipco) = r.child()?;
  if &kind != b"ipco" {
    return None;
  }
  meta.properties = parse_properties(ipco, false)?;
  while r.remaining() > 0 {
    let (kind, mut ipma) = r.child()?;
    if &kind != b"ipma" {
      return None;
    }
    let (version, flags) = ipma.full()?;
    let mut previous = 0;
    for _ in 0..ipma.u32()? {
      let item = match version {
        0 => ipma.u16()?.into(),
        _ => ipma.u32()?,
      };
      // increasing item ids
      if item <= previous {
        return None;
      }
      previous = item;
      let count = ipma.u8()?;
      let size = 1 + usize::from(flags & 1 == 1);
      let entries = ipma.bytes(usize::from(count) * size)?;
      for entry in entries.chunks_exact(size) {
        let (index, essential) = association(entry);
        let allowed = match index.checked_sub(1) {
          None => !essential,
          Some(index) => match meta.properties.get(index)? {
            Property::Rotation(_)
            | Property::Mirror(_)
            | Property::CleanAperture(_)
            | Property::Selector => essential,
            Property::A1lx => !essential,
            _ => true,
          },
        };
        if !allowed {
          return None;
        }
      }
      if entries.is_empty() {
        continue;
      }
      // at most one association list per item
      if meta.associations.len() >= MAX_ENTRIES
        || meta.associations.insert(item, (entries, size)).is_some()
      {
        return None;
      }
    }
  }
  Some(())
}

/// An 'ipma' association of 1 or 2 bytes: the essential bit, then a 7-bit or 15-bit
/// 1-based property index (0: none). Returns (index, essential).
fn association(entry: &[u8]) -> (usize, bool) {
  let value = entry
    .iter()
    .fold(0, |value, &byte| (value << 8) | usize::from(byte));
  let top = 1 << (entry.len() * 8 - 1);
  (value & (top - 1), value & top != 0)
}

fn parse_iref(mut r: Reader, meta: &mut Meta) -> Option<()> {
  let version = r.full()?.0;
  // CrabbyAvif ignores later versions
  if version > 1 {
    return Some(());
  }
  let id = |r: &mut Reader| match version {
    0 => r.u16().map(u32::from),
    _ => r.u32(),
  };
  let mut tiles = HashSet::new();
  while r.remaining() > 0 {
    let (kind, mut refs) = r.child()?;
    let from = id(&mut refs).filter(|&id| id != 0)?;
    for _ in 0..refs.u16()? {
      let to = id(&mut refs).filter(|&id| id != 0)?;
      // An item is part of another once
      if &kind == b"dimg" && !tiles.insert((from, to)) {
        return None;
      }
      push(&mut meta.references, (kind, from, to))?;
    }
  }
  Some(())
}

/// The groups of items, which are not used here
fn parse_grpl(mut r: Reader) -> Option<()> {
  while r.remaining() > 0 {
    let (_, mut group) = r.child()?;
    // version and flags, group id
    group.skip(8)?;
    let count = group.u32()?;
    group.skip(usize::try_from(count).ok()?.checked_mul(4)?)?;
  }
  Some(())
}

impl<'a> Meta<'a> {
  fn item_type(&self, item: u32) -> [u8; 4] {
    self.item_types.get(&item).copied().unwrap_or_default()
  }

  fn properties(&self, item: u32) -> impl Iterator<Item = (&Property<'a>, bool)> {
    self
      .associations
      .get(&item)
      .into_iter()
      .flat_map(|&(associations, size)| associations.chunks_exact(size))
      .map(association)
      .filter(|&(index, _)| index > 0)
      .map(|(index, essential)| (&self.properties[index - 1], essential))
  }

  /// CrabbyAvif skips an item without data (unless it is 'iden'), with an unknown
  /// essential property, or that is not an image
  fn skipped(&self, item: u32) -> bool {
    let item_type = self.item_type(item);
    let image = matches!(
      &item_type,
      b"av01" | b"grid" | b"iovl" | b"iden" | b"tmap" | b"sato"
    );
    let size = self.locations.get(&item).map_or(0, |l| l.size);
    !image
      || (&item_type != b"iden" && size == 0)
      || self
        .properties(item)
        .any(|(property, essential)| essential && matches!(property, Property::Unknown))
  }

  /// The first 'ispe' of an item
  fn size(&self, item: u32) -> Option<(u32, u32)> {
    self
      .properties(item)
      .find_map(|(property, _)| match property {
        Property::Ispe(width, height) => Some((*width, *height)),
        _ => None,
      })
  }

  fn positive_size(&self, item: u32) -> Option<(u32, u32)> {
    self
      .size(item)
      .filter(|&(width, height)| width > 0 && height > 0)
  }

  /// CrabbyAvif checks every item that it does not skip, not only the ones it decodes
  /// (Item::harvest_ispe)
  fn too_large(&self) -> bool {
    self.item_types.keys().any(|&item| {
      self
        .size(item)
        .is_some_and(|(width, height)| too_large(width, height))
        && !self.skipped(item)
    })
  }

  fn is_alpha(&self, item: u32) -> bool {
    let aux = self
      .properties(item)
      .find_map(|(property, _)| match property {
        Property::Aux(aux) => Some(*aux),
        _ => None,
      });
    aux.is_some_and(|aux| ALPHA_URNS.contains(&aux)) && &self.item_type(item) != b"sato"
  }

  /// The alpha auxiliary item of each item that has one: the lowest id of several
  fn alpha_items(&self) -> HashMap<u32, u32> {
    let mut items = HashMap::new();
    for &(kind, from, to) in &self.references {
      if &kind == b"auxl" && !self.skipped(from) && self.is_alpha(from) {
        let item = items.entry(to).or_insert(from);
        *item = from.min(*item);
      }
    }
    items
  }

  fn transforms(&self, item: u32) -> Transforms<'a> {
    Transforms::of(self.properties(item).map(|(property, _)| property))
  }

  fn extents(&self, item: u32) -> Option<Extents> {
    let location = self.locations.get(&item)?;
    let extents = match &self.idat {
      Some(idat) if location.in_idat => location
        .extents
        .iter()
        .map(|extent| {
          let start = idat.start as u64;
          (extent.end <= idat.len() as u64).then(|| start + extent.start..start + extent.end)
        })
        .collect::<Option<_>>()?,
      // without 'idat', CrabbyAvif reads construction method 1 from the file
      _ => location.extents.clone(),
    };
    Some(Extents(extents))
  }

  /// The tiles of a grid
  fn tiles(&self, grid: u32) -> impl Iterator<Item = u32> {
    let tile = move |&(kind, from, to): &([u8; 4], u32, u32)| {
      (&kind == b"dimg" && from == grid).then_some(to)
    };
    self.references.iter().filter_map(tile)
  }

  /// What the 'av1C' of an AV1 item holds, and the bit depth it says. None when CrabbyAvif rejects
  /// the item.
  fn config(&self, item: u32) -> Option<(&'a [u8], u8)> {
    if &self.item_type(item) != b"av01" || self.skipped(item) {
      return None;
    }
    self.positive_size(item)?;
    self
      .properties(item)
      .find_map(|(property, _)| match property {
        Property::Av1C { config, depth } => Some((*config, *depth)),
        _ => None,
      })
  }

  /// Whether the 'pixi' of an item, if it has one, says this bit depth
  fn has_depth(&self, item: u32, depth: u8) -> bool {
    let pixi = self
      .properties(item)
      .find_map(|(property, _)| match property {
        Property::Pixi(depth) => Some(*depth),
        _ => None,
      });
    pixi.is_none_or(|pixi| pixi == depth)
  }

  /// The sample of an AV1 item, or those of the tiles of a grid
  fn samples(&self, item: u32, data: &[u8]) -> Result<AvifSamples, AvifError> {
    if &self.item_type(item) == b"grid" && !self.skipped(item) {
      return self.grid_samples(item, self.tiles(item), data);
    }
    let progressive = |(property, _): (&Property, bool)| matches!(property, Property::A1lx);
    let samples = || {
      let (config, depth) = self.config(item)?;
      self.has_depth(item, depth).then_some(AvifSamples {
        config: config.to_vec(),
        progressive: self.properties(item).any(progressive),
        grid: None,
        samples: Samples::Item(vec![self.extents(item)?]),
      })
    };
    samples().ok_or(AvifError::Rejected)
  }

  /// The samples of `tiles`, which make a picture as `grid` says
  fn grid_samples(
    &self,
    grid: u32,
    tiles: impl Iterator<Item = u32>,
    data: &[u8],
  ) -> Result<AvifSamples, AvifError> {
    // The layout takes 8 or 12 bytes
    let layout = self
      .extents(grid)
      .filter(|layout| layout.size().is_some_and(|size| size <= 12))
      .ok_or(AvifError::Rejected)?;
    if !layout.arrived(data.len() as u64) {
      return Err(AvifError::Incomplete);
    }
    let samples = || {
      let layout = layout.parts(data)?.concat();
      let mut tiles = tiles.peekable();
      let first = *tiles.peek()?;
      let (config, depth) = self.config(first)?;
      let mut configs = HashSet::new();
      let mut extent_count = 0;
      let mut samples = Vec::new();
      for tile in tiles {
        // The tiles have the same 'av1C'. It can be large: one that several have is compared once.
        let (tile_config, _) = self.config(tile)?;
        if configs.insert(tile_config.as_ptr()) && tile_config != config {
          return None;
        }
        // Tiles can share an alpha item
        let extents = self.extents(tile)?;
        extent_count += extents.0.len();
        if extent_count > MAX_ENTRIES {
          return None;
        }
        samples.push(extents);
      }
      let grid = parse_grid(&layout, self.positive_size(grid)?, self.size(first)?)
        .filter(|_| self.has_depth(grid, depth))?;
      (samples.len() == grid.rows * grid.columns).then_some(AvifSamples {
        config: config.to_vec(),
        progressive: false,
        grid: Some(grid),
        samples: Samples::Item(samples),
      })
    };
    samples().ok_or(AvifError::Rejected)
  }
}

fn parse_grid(data: &[u8], item_size: (u32, u32), tile_size: (u32, u32)) -> Option<Grid> {
  let mut r = Reader {
    data,
    pos: 0,
    end: data.len(),
  };
  let [version, flags, rows, columns] = r.array()?;
  let mut side = || match flags & 1 {
    0 => r.u16().map(u32::from),
    _ => r.u32(),
  };
  let (width, height) = (side()?, side()?);
  (version == 0 && r.remaining() == 0 && width > 0 && height > 0 && !too_large(width, height))
    .then_some(Grid {
      rows: usize::from(rows) + 1,
      columns: usize::from(columns) + 1,
      size: (width, height),
      item_size,
      tile_size,
    })
}

/// The primary item, its alpha item and their 'prem' link
fn item_image(meta: &Meta, data: &[u8]) -> Result<AvifImage, AvifError> {
  let primary = meta.primary;
  let color = meta.samples(primary, data)?;
  let alphas = meta.alpha_items();
  let alpha = alphas.get(&primary).copied();
  let transforms = meta.transforms(primary);
  // An alpha item that is transformed is transformed like the colour item
  if alpha
    .map(|alpha| meta.transforms(alpha))
    .is_some_and(|alpha| alpha != Transforms::default() && alpha != transforms)
  {
    return Err(AvifError::Rejected);
  }
  let alpha_samples = match alpha {
    Some(alpha) => Some(meta.samples(alpha, data)?),
    // or each tile of a grid has an alpha item: all of them, or none
    None if color.grid.is_some() && meta.tiles(primary).any(|tile| alphas.contains_key(&tile)) => {
      let tiles = meta.tiles(primary).map(|tile| alphas.get(&tile).copied());
      let tiles: Vec<_> = tiles.collect::<Option<_>>().ok_or(AvifError::Rejected)?;
      Some(meta.grid_samples(primary, tiles.into_iter(), data)?)
    }
    None => None,
  };
  let mut nclx = meta
    .properties(primary)
    .filter_map(|(property, _)| match property {
      Property::Nclx(nclx) => Some(*nclx),
      _ => None,
    });
  let (nclx, second_nclx) = (nclx.next(), nclx.next());
  if second_nclx.is_some() {
    return Err(AvifError::Rejected);
  }
  let icc = meta
    .properties(primary)
    .find_map(|(property, _)| match property {
      Property::Icc(icc) => Some(*icc),
      _ => None,
    });
  Ok(AvifImage {
    profile: icc.map(|icc| profile_colors(icc, &color.config)),
    color,
    alpha: alpha_samples,
    premultiplied: alpha.is_some_and(|alpha| meta.references.contains(&(*b"prem", primary, alpha))),
    nclx,
    orientation: transforms.orientation(),
    timescale: 0,
    repetition: 0.0,
  })
}

#[derive(Default)]
struct Track<'a> {
  id: u32,
  handler: [u8; 4],
  width: u32,
  height: u32,
  timescale: u32,
  /// How often it plays after the first time, as its edit list says. Chrome repeats a track
  /// without an edit list for ever.
  repetition: f64,
  /// 'tref' auxl: the track this one is an auxiliary image of
  aux_for: Option<u32>,
  /// 'tref' prem: the track that premultiplied this one
  prem_by: Option<u32>,
  table: Option<SampleTable<'a>>,
}

/// The entries of the 'stbl' boxes, as stored
#[derive(Default)]
struct SampleTable<'a> {
  /// 'stco' (4-byte) or 'co64' (8-byte) entries, and their size
  chunk_offsets: Option<(&'a [u8], usize)>,
  /// 'stsc' entries: first chunk, samples per chunk, sample description index
  sample_to_chunk: Option<&'a [u8]>,
  /// 'stsz': the size of every sample (0: each has its own), and the sizes
  sample_sizes: Option<(u32, &'a [u8])>,
  /// 'stts' entries: sample count, sample delta
  time_to_sample: Option<&'a [u8]>,
  /// The first 'av01' sample entry
  av01: Option<SampleEntry<'a>>,
}

/// What a track reads of its properties. Not a list of up to MAX_ENTRIES boxes for each of up to
/// MAX_ENTRIES tracks.
#[derive(Clone, Copy)]
struct SampleEntry<'a> {
  /// The first 'av1C' and 'auxi'
  config: &'a [u8],
  aux: Option<&'a [u8]>,
  icc: Option<&'a [u8]>,
  orientation: Orientation,
}

/// The colours of the ICC profile of an image with this 'av1C'. Chrome fails an image with a profile
/// that it cannot use, which is sRGB here.
fn profile_colors(icc: &[u8], config: &[u8]) -> Colors {
  let is_monochrome = config.get(2).is_some_and(|flags| flags & 0x10 != 0);
  icc::colors(Some(icc), icc::rgb_or_gray(is_monochrome))
}

fn parse_moov(mut r: Reader) -> Option<Vec<Track>> {
  let mut tracks = Vec::new();
  while r.remaining() > 0 {
    let (kind, body) = r.child()?;
    if &kind == b"trak" {
      let track = parse_trak(body)?;
      if track.is_video() && (track.width == 0 || track.height == 0) {
        return None;
      }
      push(&mut tracks, track)?;
    }
  }
  (!tracks.is_empty()).then_some(tracks)
}

fn parse_trak(mut r: Reader) -> Option<Track> {
  let mut track = Track::default();
  let mut tkhd = None;
  let mut edits = None;
  while r.remaining() > 0 {
    let (kind, mut body) = r.child()?;
    match &kind {
      b"tkhd" if tkhd.is_none() => {
        let version = body.full()?.0;
        // creation and modification times
        body.skip(match version {
          0 => 8,
          1 => 16,
          _ => return None,
        })?;
        track.id = body.u32()?;
        // reserved
        body.skip(4)?;
        // all ones: the duration is not known
        tkhd = Some(match version {
          0 => Some(body.u32()?).filter(|&d| d != u32::MAX).map(u64::from),
          _ => Some(body.u64()?).filter(|&d| d != u64::MAX),
        });
        // reserved, layer, alternate group, volume, reserved, matrix
        body.skip(8 + 8 + 36)?;
        // 16.16 fixed point
        track.width = body.u32()? >> 16;
        track.height = body.u32()? >> 16;
      }
      b"tkhd" => return None,
      b"edts" if edits.is_none() => edits = Some(parse_edts(body)?),
      b"edts" => return None,
      b"tref" => {
        while body.remaining() > 0 {
          let (kind, mut ids) = body.child()?;
          // the first referenced track
          match &kind {
            b"auxl" => track.aux_for = Some(ids.u32()?),
            b"prem" => track.prem_by = Some(ids.u32()?),
            _ => {}
          }
        }
      }
      b"mdia" => {
        while body.remaining() > 0 {
          let (kind, mut mdia) = body.child()?;
          match &kind {
            b"mdhd" => {
              let times = match mdia.full()?.0 {
                0 => 8,
                1 => 16,
                _ => return None,
              };
              mdia.skip(times)?;
              track.timescale = mdia.u32()?;
            }
            b"hdlr" => track.handler = handler(mdia)?,
            b"minf" => {
              while mdia.remaining() > 0 {
                let (kind, stbl) = mdia.child()?;
                if &kind == b"stbl" {
                  if track.table.is_some() {
                    return None;
                  }
                  track.table = Some(parse_stbl(stbl)?);
                }
              }
            }
            _ => {}
          }
        }
      }
      _ => {}
    }
  }
  track.repetition = match (edits, tkhd?) {
    (None, _) | (Some(Some(_)), None) => f64::INFINITY,
    (Some(None), _) => 0.0,
    (Some(Some(_)), Some(0)) => return None,
    (Some(Some(edit)), Some(duration)) => match duration.div_ceil(edit) - 1 {
      n if n > i32::MAX as u64 => f64::INFINITY,
      n => n as f64,
    },
  };
  Some(track)
}

/// How long the one edit of a repeated track is, None when the track is not repeated
/// (ISO/IEC 23008-12, 7.7.1 and 9.6.1)
fn parse_edts(mut r: Reader) -> Option<Option<u64>> {
  let mut edits = None;
  while r.remaining() > 0 {
    let (kind, mut elst) = r.child()?;
    if &kind != b"elst" {
      continue;
    }
    if edits.is_some() {
      return None;
    }
    let (version, flags) = elst.full()?;
    edits = Some(if flags & 1 == 0 {
      None
    } else {
      if elst.u32()? != 1 {
        return None;
      }
      let duration = match version {
        0 => elst.u32()?.into(),
        1 => elst.u64()?,
        _ => return None,
      };
      if duration == 0 {
        return None;
      }
      Some(duration)
    });
  }
  edits
}

fn parse_stbl(mut r: Reader) -> Option<SampleTable> {
  let mut table = SampleTable::default();
  let mut seen = Vec::new();
  while r.remaining() > 0 {
    let (kind, mut body) = r.child()?;
    if !matches!(
      &kind,
      b"stco" | b"co64" | b"stsc" | b"stsz" | b"stts" | b"stsd"
    ) {
      continue;
    }
    // each box at most once, and only one of 'stco' and 'co64'
    let key = if &kind == b"co64" { *b"stco" } else { kind };
    if seen.contains(&key) {
      return None;
    }
    seen.push(key);
    let version = body.full()?.0;
    match &kind {
      b"stsd" => {
        if version > 1 {
          return None;
        }
        for _ in 0..body.u32()? {
          let (kind, mut entry) = body.child()?;
          if &kind == b"av01" {
            // SampleEntry and VisualSampleEntry fields
            entry.skip(78)?;
            let properties = parse_properties(entry, true)?;
            let config = properties.iter().find_map(|property| match property {
              Property::Av1C { config, .. } => Some(*config),
              _ => None,
            })?;
            let aux = properties.iter().find_map(|property| match property {
              Property::Aux(aux) => Some(*aux),
              _ => None,
            });
            let icc = properties.iter().find_map(|property| match property {
              Property::Icc(icc) => Some(*icc),
              _ => None,
            });
            let orientation = Transforms::of(properties.iter()).orientation();
            table.av01.get_or_insert(SampleEntry {
              config,
              aux,
              icc,
              orientation,
            });
          }
        }
      }
      _ if version != 0 => return None,
      b"stsz" => {
        let size = body.u32()?;
        let count = body.u32()?;
        let sizes = if size == 0 {
          body.entries(count, 4)?
        } else {
          &[]
        };
        table.sample_sizes = Some((size, sizes));
      }
      _ => {
        let count = body.u32()?;
        match &kind {
          b"stco" => table.chunk_offsets = Some((body.entries(count, 4)?, 4)),
          b"co64" => table.chunk_offsets = Some((body.entries(count, 8)?, 8)),
          b"stts" => table.time_to_sample = Some(body.entries(count, 8)?),
          _ => {
            let entries = body.entries(count, 12)?;
            // first chunks start at 1 and increase; description indexes are not 0
            let mut previous = 0;
            for entry in entries.as_chunks::<12>().0 {
              let first = be32(&entry[0..4]);
              if first <= previous || (previous == 0 && first != 1) || be32(&entry[8..12]) == 0 {
                return None;
              }
              previous = first;
            }
            table.sample_to_chunk = Some(entries);
          }
        }
      }
    }
  }
  Some(table)
}

impl<'a> Track<'a> {
  fn is_video(&self) -> bool {
    matches!(&self.handler, b"pict" | b"vide" | b"auxv")
  }

  /// The sample entry of a video track with AV1 samples
  fn av01(&self) -> Option<SampleEntry<'a>> {
    let table = self.table.as_ref()?;
    let chunks = table
      .chunk_offsets
      .is_some_and(|(offsets, _)| !offsets.is_empty());
    (self.is_video() && self.id != 0 && chunks)
      .then_some(table.av01)
      .flatten()
  }

  /// Whether the auxi type is alpha. A track without one is assumed to be alpha.
  fn is_alpha(&self) -> bool {
    let aux = self.av01().and_then(|entry| entry.aux);
    aux.is_none_or(|aux| ALPHA_URNS.contains(&aux))
  }

  /// The samples, or why there are none: this reader does not handle them, or one ends past
  /// `size_hint` (the first one, like CrabbyAvif)
  fn samples(&self, size_hint: u64) -> Result<AvifSamples, AvifError> {
    let config = self.av01().ok_or(AvifError::Rejected)?.config;
    let table = self.table.as_ref().ok_or(AvifError::Rejected)?;
    let (offsets, width) = table.chunk_offsets.ok_or(AvifError::Rejected)?;
    let (size, sizes) = table.sample_sizes.unwrap_or_default();
    let mut sample_to_chunk = table
      .sample_to_chunk
      .unwrap_or_default()
      .as_chunks::<12>()
      .0
      .iter();
    let mut next_entry = sample_to_chunk.next();
    let mut per_chunk = 0;
    let mut samples = Vec::new();
    for (chunk, offset) in offsets.chunks_exact(width).enumerate() {
      // the last stsc entry that starts at or before this (1-based) chunk
      while let Some(entry) = next_entry.filter(|e| be32(&e[0..4]) as usize <= chunk + 1) {
        per_chunk = be32(&entry[4..8]) as usize;
        next_entry = sample_to_chunk.next();
      }
      if per_chunk == 0 || per_chunk > MAX_IMAGE_COUNT - samples.len() {
        return Err(AvifError::Rejected);
      }
      let mut offset = match width {
        4 => be32(offset).into(),
        _ => u64::from_be_bytes(offset.try_into().map_err(|_| AvifError::Rejected)?),
      };
      for _ in 0..per_chunk {
        let size = match size {
          0 => be32(
            sizes
              .get(samples.len() * 4..samples.len() * 4 + 4)
              .ok_or(AvifError::Rejected)?,
          ),
          size => size,
        };
        if size == 0 {
          return Err(AvifError::Rejected);
        }
        // checked before the sample is kept: a complete file stops at the first sample past
        // its end, not after millions of them
        let end = offset.saturating_add(size.into());
        if end > size_hint {
          return Err(AvifError::PastSizeHint);
        }
        samples.push(TrackSample {
          offset,
          size,
          duration: 0,
        });
        offset = end;
      }
    }
    // the delta of the 'stts' run a sample is in; samples past the table keep the
    // last delta, and without a table it is 1
    let mut runs = table
      .time_to_sample
      .unwrap_or_default()
      .as_chunks::<8>()
      .0
      .iter();
    let (mut run_end, mut delta) = (0u64, 1);
    for (index, sample) in samples.iter_mut().enumerate() {
      while index as u64 >= run_end {
        let Some(run) = runs.next() else { break };
        run_end = run_end.saturating_add(be32(&run[0..4]).into());
        delta = be32(&run[4..8]);
      }
      sample.duration = delta;
    }
    Ok(AvifSamples {
      grid: None,
      config: config.to_vec(),
      progressive: false,
      samples: Samples::Track(samples),
    })
  }
}

/// The first colour track, its alpha track and their 'prem' link
fn track_image(tracks: &[Track], size_hint: u64) -> Result<AvifImage, AvifError> {
  let color = tracks
    .iter()
    .find(|t| t.av01().is_some() && t.aux_for.is_none())
    .ok_or(AvifError::Rejected)?;
  let alpha = tracks
    .iter()
    .find(|t| t.av01().is_some() && t.aux_for == Some(color.id) && t.is_alpha());
  // CrabbyAvif builds the colour samples, then the alpha samples, then compares their counts
  let color_samples = color.samples(size_hint)?;
  let alpha_samples = alpha.map(|a| a.samples(size_hint)).transpose()?;
  if alpha_samples
    .as_ref()
    .is_some_and(|a| a.len() != color_samples.len())
  {
    return Err(AvifError::Rejected);
  }
  Ok(AvifImage {
    alpha: alpha_samples,
    color: color_samples,
    premultiplied: alpha.is_some_and(|alpha| color.prem_by == Some(alpha.id)),
    nclx: None,
    profile: color
      .av01()
      .and_then(|entry| Some(profile_colors(entry.icc?, entry.config))),
    orientation: color
      .av01()
      .map(|entry| entry.orientation)
      .unwrap_or_default(),
    timescale: color.timescale,
    repetition: color.repetition,
  })
}

/// A cursor over `data[pos..end]`. Positions are offsets in the whole file.
#[derive(Clone, Copy)]
struct Reader<'a> {
  data: &'a [u8],
  pos: usize,
  end: usize,
}

impl<'a> Reader<'a> {
  fn remaining(&self) -> usize {
    self.end - self.pos
  }

  fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
    let end = self.pos.checked_add(count).filter(|&end| end <= self.end)?;
    let bytes = &self.data[self.pos..end];
    self.pos = end;
    Some(bytes)
  }

  fn skip(&mut self, count: usize) -> Option<()> {
    self.bytes(count).map(drop)
  }

  fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
    self.bytes(N)?.try_into().ok()
  }

  fn u8(&mut self) -> Option<u8> {
    self.array().map(u8::from_be_bytes)
  }

  fn u16(&mut self) -> Option<u16> {
    self.array().map(u16::from_be_bytes)
  }

  fn u32(&mut self) -> Option<u32> {
    self.array().map(u32::from_be_bytes)
  }

  fn u64(&mut self) -> Option<u64> {
    self.array().map(u64::from_be_bytes)
  }

  /// An unsigned integer of 0, 4 or 8 bytes
  fn uint(&mut self, size: u8) -> Option<u64> {
    match size {
      0 => Some(0),
      4 => self.u32().map(u64::from),
      _ => self.u64(),
    }
  }

  /// FullBox version and flags
  fn full(&mut self) -> Option<(u8, u32)> {
    let value = self.u32()?;
    Some(((value >> 24) as u8, value & 0x00FF_FFFF))
  }

  /// A NUL-terminated string, without the NUL
  fn c_string(&mut self) -> Option<&'a [u8]> {
    let length = self.data[self.pos..self.end].iter().position(|&b| b == 0)?;
    let string = self.bytes(length)?;
    self.skip(1)?;
    Some(string)
  }

  /// `count` table entries of `size` bytes
  fn entries(&mut self, count: u32, size: usize) -> Option<&'a [u8]> {
    self.bytes(usize::try_from(count).ok()?.checked_mul(size)?)
  }

  /// A box header: the type, and the box size from its start (0: to the end of the file)
  fn header(&mut self) -> Option<([u8; 4], u64)> {
    let size = self.u32()?;
    let kind = self.array()?;
    let size = match size {
      1 => self.u64()?,
      size => size.into(),
    };
    if &kind == b"uuid" {
      self.skip(16)?;
    }
    Some((kind, size))
  }

  /// The next child box: its type and a reader over its payload
  fn child(&mut self) -> Option<([u8; 4], Reader<'a>)> {
    let start = self.pos;
    let (kind, size) = self.header()?;
    let end = start.checked_add(usize::try_from(size).ok()?)?;
    // a size of 0 (to the end of the file) is only valid at the top level
    if end < self.pos || end > self.end {
      return None;
    }
    let body = Reader {
      pos: self.pos,
      end,
      ..*self
    };
    self.pos = end;
    Some((kind, body))
  }
}

fn slice<'d>(data: &'d [u8], range: &Range<u64>) -> Option<&'d [u8]> {
  data.get(usize::try_from(range.start).ok()?..usize::try_from(range.end).ok()?)
}

fn be32(bytes: &[u8]) -> u32 {
  u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn push<T>(list: &mut Vec<T>, value: T) -> Option<()> {
  (list.len() < MAX_ENTRIES).then(|| list.push(value))
}

#[cfg(test)]
mod tests {
  use super::{
    ALPHA_URNS, AvifError, AvifImage, AvifSamples, Extents, Grid, Nclx, Reader, STREAM_SIZE_HINT,
    Samples, association, be32, parse_meta, parse_moov,
  };
  use crate::webcodecs::orientation::Orientation;
  use std::ops::Range;

  /// AVIF files from the Chrome 155 comparison (avifenc 1.4.2, MP4Box), and two of them
  /// rewritten. Each test says what Chrome decodes from them.
  fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
      "{}/__test__/fixtures/avif/{name}",
      env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
  }

  /// The image that is decoded first
  fn parse(
    data: &[u8],
    prefer_animation: Option<bool>,
    size_hint: u64,
  ) -> Result<AvifImage, AvifError> {
    let mut file = super::parse(data, prefer_animation, size_hint)?;
    Ok(file.images.swap_remove(file.selected).unwrap())
  }

  fn outcome(data: &[u8], prefer_animation: Option<bool>) -> &'static str {
    match parse(data, prefer_animation, STREAM_SIZE_HINT) {
      Ok(_) => "image",
      Err(AvifError::Incomplete) => "incomplete",
      Err(AvifError::PastSizeHint) => "past size hint",
      Err(AvifError::Rejected) => "rejected",
    }
  }

  fn parsed(data: &[u8], prefer_animation: Option<bool>) -> AvifImage {
    match parse(data, prefer_animation, STREAM_SIZE_HINT) {
      Ok(image) => image,
      _ => panic!("{}", outcome(data, prefer_animation)),
    }
  }

  fn samples(data: &[u8], samples: &AvifSamples) -> Vec<Vec<u8>> {
    (0..samples.len())
      .flat_map(|i| samples.frame(data, i).expect("sample bytes"))
      .map(|parts| parts.concat())
      .collect()
  }

  fn bytes(data: &[u8], ranges: &[(usize, usize)]) -> Vec<Vec<u8>> {
    ranges
      .iter()
      .map(|&(offset, size)| data[offset..offset + size].to_vec())
      .collect()
  }

  fn boxed(kind: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut b = (payload.len() as u32 + 8).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(payload);
    b
  }

  fn patch(data: &[u8], offset: usize, bytes: &[u8]) -> Vec<u8> {
    let mut data = data.to_vec();
    data[offset..offset + bytes.len()].copy_from_slice(bytes);
    data
  }

  /// Every position of `needle` in `data`
  fn find(data: &[u8], needle: &[u8]) -> Vec<usize> {
    (0..=data.len() - needle.len())
      .filter(|&i| data[i..].starts_with(needle))
      .collect()
  }

  /// The start of the only box whose type (and following bytes) are `kind`
  fn box_at(data: &[u8], kind: &[u8]) -> usize {
    let found = find(data, kind);
    assert_eq!(found.len(), 1);
    found[0] - 4
  }

  fn without_alpha(data: &[u8]) -> bool {
    matches!(parse(data, None, STREAM_SIZE_HINT), Ok(image) if image.alpha.is_none())
  }

  #[test]
  fn reads_a_still_item() {
    // Chrome: I420 64x48
    let data = fixture("s8_420.avif");
    let image = parsed(&data, None);
    let color = &image.color;
    assert_eq!(color.config, [0x81, 0x00, 0x0c, 0x00]);
    assert_eq!(samples(&data, color), bytes(&data, &[(275, 854)]));
    assert!(!color.is_progressive());
    assert!(color.decode_error_on_truncation(274));
    assert!(!color.decode_error_on_truncation(275));
    assert_eq!(color.duration(0), 0);
    assert!(color.frame(&data, 1).is_none());
    assert!(image.alpha.is_none() && !image.premultiplied);
    let nclx = Nclx {
      primaries: 1,
      transfer: 13,
      matrix: 6,
      full_range: true,
    };
    assert_eq!(image.nclx, Some(nclx));
    assert_eq!(image.timescale, 0);
  }

  #[test]
  fn reads_alpha_items() {
    // Chrome: BGRA
    let data = fixture("a8_420.avif");
    let image = parsed(&data, None);
    let alpha = image.alpha.as_ref().expect("alpha");
    assert_eq!(samples(&data, &image.color), bytes(&data, &[(852, 854)]));
    assert!(image.color.decode_error_on_truncation(530));
    assert!(!image.color.decode_error_on_truncation(852));
    assert_eq!(samples(&data, alpha), bytes(&data, &[(430, 422)]));
    assert_eq!(alpha.config, [0x81, 0x00, 0x1c, 0x00]);
    assert!(!image.premultiplied);

    // Chrome: I420. A depth auxiliary image is not alpha.
    let depth = find(&data, b"auxiliary:alpha")[0] + 10;
    assert!(without_alpha(&patch(&data, depth, b"depth")));

    // MP4Box: every alpha sample is 255, offsets from base_offset. Chrome: BGRA.
    let data = fixture("aopitem8_420.avif");
    let image = parsed(&data, None);
    assert_eq!(samples(&data, &image.color), bytes(&data, &[(450, 854)]));
    let alpha = image.alpha.as_ref().expect("alpha");
    assert_eq!(samples(&data, alpha), bytes(&data, &[(1304, 25)]));

    // 'prem'. Chrome: BGRA, un-premultiplied.
    let data = fixture("p8_420.avif");
    let image = parsed(&data, None);
    assert!(image.premultiplied);
    assert_eq!(samples(&data, &image.color), bytes(&data, &[(866, 872)]));
    let alpha = image.alpha.as_ref().expect("alpha");
    assert_eq!(samples(&data, alpha), bytes(&data, &[(444, 422)]));
  }

  #[test]
  fn joins_item_extents() {
    // avifenc --progressive: two extents. Chrome: I420 from both.
    let data = fixture("prog8_420.avif");
    let image = parsed(&data, None);
    assert!(image.color.is_progressive());
    assert_eq!(
      samples(&data, &image.color),
      [bytes(&data, &[(299, 104), (403, 987)]).concat()]
    );

    // Merging multiple extents is a hard error when truncated, regardless of a1lx.
    let item = |extents: Vec<Range<u64>>| AvifSamples {
      config: Vec::new(),
      progressive: false,
      grid: None,
      samples: Samples::Item(vec![Extents(extents)]),
    };
    let multi = item(vec![0..10, 20..30]);
    assert!(multi.decode_error_on_truncation(5));
    assert!(multi.decode_error_on_truncation(15));
    assert!(multi.decode_error_on_truncation(25));
    let single = item(std::iter::once(20..30).collect());
    assert!(!single.decode_error_on_truncation(25));
    assert!(single.decode_error_on_truncation(19));
    assert!(!single.decode_error_on_truncation(30));

    // a8_420.avif with iloc v2 (and index fields): the colour item in 'idat' as two
    // extents in reverse order, the alpha item in mdat. Chrome: the same BGRA bytes.
    let a8 = fixture("a8_420.avif");
    let original = parsed(&a8, None);
    let data = fixture("idat8_420a.avif");
    let image = parsed(&data, None);
    assert_eq!(samples(&data, &image.color), samples(&a8, &original.color));
    assert_eq!(
      samples(&data, image.alpha.as_ref().unwrap()),
      samples(&a8, original.alpha.as_ref().unwrap())
    );
  }

  #[test]
  fn finds_samples_past_the_size_hint_like_crabbyavif() {
    // s8_420: an item of 854 bytes at 275. Cut to 1029 bytes, it ends past the data but is
    // not larger: Chrome fails the decode, not the metadata.
    let color = parsed(&fixture("s8_420.avif"), None).color;
    assert!(!color.past_size_hint(1029));
    assert!(color.past_size_hint(853));
    // prog8_420: 104 + 987 bytes
    let color = parsed(&fixture("prog8_420.avif"), None).color;
    assert!(!color.past_size_hint(1091));
    assert!(color.past_size_hint(1090));
    // anim8_420: the last track sample ends at 3559
    let color = parsed(&fixture("anim8_420.avif"), None).color;
    assert!(!color.past_size_hint(3559));
    assert!(color.past_size_hint(3558));
  }

  #[test]
  fn stops_at_the_first_track_sample_past_the_size_hint() {
    // avis1_8_420 with 2,592,000 samples of 1 byte in its one chunk at 962 (CrabbyAvif's image
    // count limit): the ones from sample 996 on end past the 1958-byte file
    let data = fixture("avis1_8_420.avif");
    let data = patch(
      &data,
      box_at(&data, b"stsc") + 20,
      &2_592_000u32.to_be_bytes(),
    );
    let data = patch(&data, box_at(&data, b"stsz") + 12, &1u32.to_be_bytes());
    // All the data is in: Chrome fails the metadata at sample 996, before it builds the others
    // (CrabbyAvif's Tile::create_from_track checks the size hint, then pushes the sample).
    let len = data.len() as u64;
    assert_eq!(outcome_with(&data, len), "past size hint");
    // The same bytes while they stream in (256 MB size hint): all 2,592,000, like Chrome
    let Ok(image) = parse(&data, None, STREAM_SIZE_HINT) else {
      panic!("{}", outcome_with(&data, STREAM_SIZE_HINT));
    };
    assert_eq!(image.color.len(), 2_592_000);
    // the last sample that fits, and the first that does not
    assert_eq!(outcome_with(&data, 962 + 2_592_000), "image");
    assert_eq!(outcome_with(&data, 962 + 2_592_000 - 1), "past size hint");

    // panim8_420a: colour track 1 at 2641, alpha track 2 at 1833, 3 samples each. Only the
    // alpha track past the hint: CrabbyAvif fails the alpha tile, not the sample counts.
    let data = fixture("panim8_420a.avif");
    let alpha_per_chunk = find(&data, b"stsc")[1] + 16;
    let data = patch(&data, alpha_per_chunk, &2_592_000u32.to_be_bytes());
    let alpha_size = find(&data, b"stsz")[1] + 8;
    let data = patch(&data, alpha_size, &1u32.to_be_bytes());
    assert_eq!(outcome_with(&data, data.len() as u64), "past size hint");
    // while it streams in, the sample counts differ (3 and 2,592,000): Chrome rejects it
    assert_eq!(outcome_with(&data, STREAM_SIZE_HINT), "rejected");
  }

  #[test]
  fn an_image_over_crabbyavifs_limits_is_too_large() {
    let still = |width: u32, height: u32| {
      let data = fixture("s8_420.avif");
      let size = [width.to_be_bytes(), height.to_be_bytes()].concat();
      outcome(&patch(&data, box_at(&data, b"ispe") + 12, &size), None)
    };
    // Chrome opens the first four, and rejects the others
    assert_eq!(still(16384, 16384), "image");
    assert_eq!(still(32768, 8192), "image");
    assert_eq!(still(8192, 32768), "image");
    assert_eq!(still(32768, 1), "image");
    assert_eq!(still(16384, 16385), "rejected");
    assert_eq!(still(32769, 1), "rejected");
    assert_eq!(still(1, 32769), "rejected");
    assert_eq!(still(u32::MAX, u32::MAX), "rejected");
    // the size of a track, at the end of its 'tkhd'
    let data = fixture("avis1_8_420.avif");
    let end = box_at(&data, b"tkhd") + 92;
    let track = |width: u16, height: u16| {
      let size = [width, 0, height, 0].map(u16::to_be_bytes).concat();
      outcome(&patch(&data, end - 8, &size), None)
    };
    assert_eq!(track(16384, 16384), "image");
    assert_eq!(track(16384, 16385), "rejected");
  }

  fn outcome_with(data: &[u8], size_hint: u64) -> &'static str {
    match parse(data, None, size_hint) {
      Ok(_) => "image",
      Err(AvifError::Incomplete) => "incomplete",
      Err(AvifError::PastSizeHint) => "past size hint",
      Err(AvifError::Rejected) => "rejected",
    }
  }

  /// s8_420.avif with its item in `extents` (offsets in the original file: from the item on,
  /// they move with the bytes after the bigger iloc box)
  fn s8_with_extents(extents: &[(u32, u32)]) -> Vec<u8> {
    let s8 = fixture("s8_420.avif");
    let (meta, iloc, item) = (32, box_at(&s8, b"iloc"), 275);
    let count = extents.len() as u32;
    let delta = 8 * count - 8;
    // version 0, 4-byte offsets and lengths, item 1
    let mut iloc_box = (22 + 8 * count).to_be_bytes().to_vec();
    iloc_box.extend_from_slice(b"iloc\0\0\0\0\x44\0\0\x01\0\x01\0\0");
    iloc_box.extend_from_slice(&(count as u16).to_be_bytes());
    for &(offset, length) in extents {
      let offset = if offset >= item {
        offset + delta
      } else {
        offset
      };
      iloc_box.extend_from_slice(&offset.to_be_bytes());
      iloc_box.extend_from_slice(&length.to_be_bytes());
    }
    let meta_size = u32::from_be_bytes(s8[meta..meta + 4].try_into().unwrap()) + delta;
    [
      &s8[..meta],
      &meta_size.to_be_bytes(),
      &s8[meta + 4..iloc],
      &iloc_box,
      &s8[iloc + 30..],
    ]
    .concat()
  }

  #[test]
  fn bounds_items_with_overlapping_extents() {
    let s8 = fixture("s8_420.avif");
    assert_eq!(s8_with_extents(&[(275, 854)]), s8);
    let item = &s8[275..1129];
    // Extents that overlap by 100 bytes: 954 bytes, not more than the file. Chrome decodes
    // them (EncodingError: they are not AV1).
    let data = s8_with_extents(&[(275, 500), (675, 454)]);
    let color = parsed(&data, None).color;
    assert!(!color.past_size_hint(data.len() as u64));
    assert_eq!(
      samples(&data, &color),
      [[&item[..500], &item[400..]].concat()]
    );
    // The item twice: larger than the file. Chrome rejects the complete file and decodes the
    // stream (I420), whose size hint is 256 MB.
    let data = s8_with_extents(&[(275, 854), (275, 854)]);
    let color = parsed(&data, None).color;
    assert!(color.past_size_hint(data.len() as u64));
    assert!(!color.past_size_hint(STREAM_SIZE_HINT));
    assert_eq!(samples(&data, &color), [item.repeat(2)]);
    // 65535 extents of the first 4100 bytes: 269 MB from a 525 KB file. Chrome rejects it,
    // also while it streams in, and it has no bytes here (nothing is allocated).
    let data = s8_with_extents(&[(0, 4100); 65535]);
    let color = parsed(&data, None).color;
    assert!(color.past_size_hint(STREAM_SIZE_HINT));
    assert!(!color.arrived(data.len(), 0));
    assert!(color.frame(&data, 0).is_none());
    // 65535 extents of the first 4096 bytes: 268,431,360 bytes, just under the stream size
    // hint. Whether it has arrived needs only the data length, and its parts borrow the data:
    // the item is built once, into the packet.
    let data = s8_with_extents(&[(0, 4096); 65535]);
    let color = parsed(&data, None).color;
    assert!(!color.past_size_hint(STREAM_SIZE_HINT));
    assert!(color.arrived(data.len(), 0));
    assert!(color.arrived(4096, 0));
    assert!(!color.arrived(4095, 0));
    let [parts] = &color.frame(&data, 0).expect("sample parts")[..] else {
      panic!("one sample");
    };
    assert_eq!(parts.len(), 65535);
    assert!(
      parts
        .iter()
        .all(|part| part.len() == 4096 && part.as_ptr() == data.as_ptr())
    );
    // 300 extents of the first 1000 bytes: the bytes of each
    let data = s8_with_extents(&[(0, 1000); 300]);
    let color = parsed(&data, None).color;
    assert!(!color.past_size_hint(STREAM_SIZE_HINT));
    assert_eq!(samples(&data, &color), [data[..1000].repeat(300)]);
    // two extents of 144 MB: past the stream size hint, and past the data
    let data = s8_with_extents(&[(275, 0x900_0000), (275, 0x900_0000)]);
    let color = parsed(&data, None).color;
    assert!(color.past_size_hint(STREAM_SIZE_HINT));
    assert!(color.frame(&data, 0).is_none());
    // a size that overflows is past every size hint
    assert_eq!(Extents(vec![0..u64::MAX, 0..1]).size(), None);
    assert_eq!(Extents(vec![0..u64::MAX, 5..5]).size(), Some(u64::MAX));
  }

  #[test]
  fn reads_tracks() {
    // Chrome: BGRX x3 at 0, 33333 and 66666 us
    let data = fixture("anim8_420.avif");
    let image = parsed(&data, None);
    let color = &image.color;
    assert_eq!(
      samples(&data, color),
      bytes(&data, &[(1001, 940), (1941, 830), (2771, 788)])
    );
    assert_eq!(color.config, [0x81, 0x00, 0x0c, 0x00]);
    assert_eq!(image.timescale, 30);
    assert_eq!(
      (0..3).map(|i| color.duration(i)).collect::<Vec<_>>(),
      [1; 3]
    );
    assert!(color.frame(&data, 3).is_none());
    assert!(image.alpha.is_none() && image.nclx.is_none());

    // An alpha track and 'prem'. Chrome: BGRA x3, un-premultiplied.
    let data = fixture("panim8_420a.avif");
    let panim = parsed(&data, None);
    assert_eq!(
      samples(&data, &panim.color),
      bytes(&data, &[(2641, 1124), (3765, 962), (4727, 896)])
    );
    let alpha = panim.alpha.as_ref().expect("alpha");
    assert_eq!(
      samples(&data, alpha),
      bytes(&data, &[(1833, 586), (2419, 123), (2542, 99)])
    );
    assert!(panim.premultiplied);

    // The same samples in two chunks (2 samples, then 1) with co64 offsets, two stsc
    // entries, and colour stts runs (1, 1), (0, 9), (1, 2). Chrome: the same bytes,
    // durations 33333, 66666 and 66666 us.
    let tables = fixture("tables_panim8_420a.avif");
    let image = parsed(&tables, None);
    assert_eq!(samples(&tables, &image.color), samples(&data, &panim.color));
    assert_eq!(
      samples(&tables, image.alpha.as_ref().unwrap()),
      samples(&data, alpha)
    );
    let durations: Vec<_> = (0..3).map(|i| image.color.duration(i)).collect();
    assert_eq!((image.timescale, durations), (30, vec![1, 2, 2]));
    assert!(image.premultiplied);

    // tref 'prem' renamed. Chrome: BGRA, other bytes.
    let prem = box_at(&data, b"prem\0\0\0\x02") + 4;
    let image = parsed(&patch(&data, prem, b"xxxx"), None);
    assert!(image.alpha.is_some() && !image.premultiplied);
    // auxi type depth. Chrome: BGRX.
    let depth = find(&data, b"auxiliary:alpha")[1] + 10;
    assert!(without_alpha(&patch(&data, depth, b"depth")));
    // no auxi box: alpha. Chrome: the same BGRA bytes.
    let auxi = box_at(&data, b"auxi\0\0\0\0urn") + 4;
    let image = parsed(&patch(&data, auxi, b"xxxx"), None);
    assert_eq!(
      samples(&data, image.alpha.as_ref().unwrap()),
      samples(&data, alpha)
    );

    // 2 alpha samples for 3 colour samples. Chrome rejects it.
    let per_chunk = find(&data, b"stsc")[1] + 16;
    let alpha2 = patch(&data, per_chunk, &2u32.to_be_bytes());
    assert_eq!(outcome(&alpha2, None), "rejected");

    // MP4Box: one frame, 'stsz' with one size for all samples. Chrome: I420.
    let data = fixture("avis1_8_420.avif");
    let image = parsed(&data, None);
    assert_eq!(samples(&data, &image.color), bytes(&data, &[(962, 938)]));
    assert_eq!((image.timescale, image.color.duration(0)), (15360, 512));
  }

  #[test]
  fn chooses_the_source_like_chrome() {
    // (file, preferAnimation, Chrome frame count)
    let anim = fixture("anim8_420.avif");
    let a8 = fixture("a8_420.avif");
    let s8 = fixture("s8_420.avif");
    let cases = [
      // major brand 'avis'
      (anim.clone(), None, 3),
      (anim.clone(), Some(false), 1),
      (anim.clone(), Some(true), 3),
      // major brand 'avif', 'avis' compatible
      (patch(&anim, 8, b"avif"), None, 1),
      (patch(&anim, 8, b"avif"), Some(true), 3),
      // major brand 'mif1', 'avif' and 'avis' compatible
      (patch(&anim, 8, b"mif1"), None, 3),
      (patch(&anim, 8, b"mif1"), Some(false), 1),
      // major brand 'mif1', 'avif' compatible, no moov
      (patch(&a8, 8, b"mif1"), None, 1),
      // Chrome rejects the last two, where there is no animation to prefer
      (patch(&a8, 8, b"mif1"), Some(true), 1),
      (s8.clone(), Some(true), 1),
    ];
    for (i, (data, prefer_animation, frames)) in cases.iter().enumerate() {
      let image = parsed(data, *prefer_animation);
      assert_eq!(image.color.len(), *frames, "case {i}");
    }
    // the primary item of an 'avis' file: the first track sample here, with alpha
    let item = parsed(&anim, Some(false));
    assert_eq!(samples(&anim, &item.color), bytes(&anim, &[(1001, 940)]));
    let panim = fixture("panim8_420a.avif");
    let item = parsed(&panim, Some(false));
    assert_eq!(item.timescale, 0);
    assert!(item.alpha.is_some() && item.premultiplied);

    // Chrome rejects these. 'avis' without 'moov' waits for it (the caller then fails the
    // complete data); a file without the 'avif' and 'avis' brands, or that needs 'mini', is
    // declined.
    for prefer_animation in [None, Some(false), Some(true)] {
      assert_eq!(
        outcome(&patch(&s8, 8, b"avis"), prefer_animation),
        "incomplete"
      );
      assert_eq!(
        outcome(&patch(&s8, 20, b"avis"), prefer_animation),
        "incomplete"
      );
      let no_brand = patch(&patch(&s8, 8, b"mif1"), 16, b"mif1");
      assert_eq!(outcome(&no_brand, prefer_animation), "rejected");
      assert_eq!(
        outcome(&patch(&s8, 8, b"mif3avif"), prefer_animation),
        "rejected"
      );
    }
  }

  #[test]
  fn reads_the_tiles_of_a_grid() {
    // Chrome: I420 128x128 from four tiles
    let data = fixture("grid8_420.avif");
    let image = parsed(&data, None);
    let grid = Grid {
      rows: 2,
      columns: 2,
      size: (128, 128),
      item_size: (128, 128),
      tile_size: (64, 64),
    };
    assert_eq!(image.color.grid, Some(grid));
    assert_eq!(image.color.len(), 1);
    assert!(image.alpha.is_none());
    // 'mdat' has the layout of the grid, then items 2 to 5
    let tiles = samples(&data, &image.color);
    assert_eq!(tiles.len(), 4);
    let mdat = box_at(&data, b"mdat") + 8;
    assert_eq!(tiles.concat(), data[mdat + 8..]);

    // The tiles stick out of the picture, and each has an alpha item
    let data = fixture("grid8_100x90a.avif");
    let image = parsed(&data, None);
    let grid = Grid {
      size: (100, 90),
      item_size: (100, 90),
      ..grid
    };
    assert_eq!(image.color.grid, Some(grid));
    let alpha = image.alpha.as_ref().expect("alpha");
    assert_eq!(alpha.grid, Some(grid));
    assert_eq!(samples(&data, alpha).len(), 4);
    assert!(!image.premultiplied);
  }

  #[test]
  fn rejects_a_grid_whose_items_do_not_fit() {
    // Chrome rejects all of these
    let data = fixture("grid8_420.avif");
    let changed = |name: &[u8], offset: usize, bytes: &[u8]| {
      outcome(&patch(&data, box_at(&data, name) + offset, bytes), None)
    };
    // the type of the last tile
    let last_tile = find(&data, b"infe")[4] + 4;
    assert_eq!(
      outcome(&patch(&data, last_tile + 8, b"hvc1"), None),
      "rejected"
    );
    // an item without its size, an empty tile, and another bit depth than the tiles
    let ispe = find(&data, b"ispe");
    for size in ispe {
      let no_height = patch(&data, size + 12, &[0; 4]);
      assert_eq!(outcome(&no_height, None), "rejected");
    }
    assert_eq!(changed(b"pixi", 13, &[10, 10, 10]), "rejected");
    // 'dimg' of item 1: count, then the items
    assert_eq!(changed(b"dimg", 10, &[0, 3]), "rejected");
    assert_eq!(changed(b"dimg", 12, &[0, 3]), "rejected");
    // a tile twice
    assert_eq!(changed(b"dimg", 18, &[0, 2]), "rejected");
    // a size over CrabbyAvif's limits
    assert_eq!(changed(b"mdat", 12, &[0xFF; 4]), "rejected");
  }

  #[test]
  fn tiles_that_share_a_large_item_do_not_multiply_it() {
    // One alpha item can belong to every tile. Its extents are copied for each of them.
    let data = fixture("grid8_420.avif");
    let body = Reader {
      data: &data,
      pos: box_at(&data, b"meta") + 8,
      end: box_at(&data, b"mdat"),
    };
    let mut meta = parse_meta(body).expect("meta");
    let tile = meta.locations.get_mut(&2).expect("item 2");
    tile.extents = vec![0..1; 65535];
    let samples = |tiles| meta.grid_samples(1, std::iter::repeat_n(2, tiles), &data);
    assert!(samples(4).is_ok());
    assert!(matches!(samples(5), Err(AvifError::Rejected)));

    // 64 MiB for each tile, all from the same 4096 bytes
    let grid = |tiles| AvifSamples {
      config: Vec::new(),
      progressive: false,
      grid: None,
      samples: Samples::Item(
        std::iter::repeat_with(|| Extents(vec![0..4096; 16384]))
          .take(tiles)
          .collect(),
      ),
    };
    assert!(grid(4).arrived(4096, 0));
    assert!(!grid(5).arrived(4096, 0));
  }

  /// End of the bytes of sample `index`
  fn sample_end(samples: &AvifSamples, index: usize) -> u64 {
    match &samples.samples {
      Samples::Item(tiles) => {
        let extents = tiles.iter().flat_map(|Extents(extents)| extents);
        extents.map(|extent| extent.end).max().unwrap()
      }
      Samples::Track(samples) => samples[index].offset + u64::from(samples[index].size),
    }
  }

  #[test]
  fn waits_for_the_boxes_the_brands_need() {
    for name in [
      "s8_420.avif",
      "a8_420.avif",
      "aopitem8_420.avif",
      "p8_420.avif",
      "prog8_420.avif",
      "idat8_420a.avif",
      "anim8_420.avif",
      "panim8_420a.avif",
      "tables_panim8_420a.avif",
      "avis1_8_420.avif",
      "grid8_420.avif",
    ] {
      let data = fixture(name);
      // the boxes the brands need ('meta', also 'moov' for 'avis') come before 'mdat', which
      // starts with the layout of the grid
      let layout = if name.starts_with("grid") { 16 } else { 0 };
      let needed = box_at(&data, b"mdat") + layout;
      let full = parse(&data, None, STREAM_SIZE_HINT);
      for length in 0..=data.len() {
        let prefix = &data[..length];
        match (parse(prefix, None, STREAM_SIZE_HINT), &full) {
          (Err(AvifError::Incomplete), _) => assert!(length < needed, "{name} {length}"),
          (Ok(image), Ok(full)) => {
            assert!(length >= needed, "{name} {length}");
            assert_eq!(image.color.len(), full.color.len());
            assert_eq!(image.alpha.is_some(), full.alpha.is_some());
            let both = [(&image.color, &full.color)]
              .into_iter()
              .chain(image.alpha.as_ref().zip(full.alpha.as_ref()));
            for (part, full_part) in both {
              for i in 0..part.len() {
                let arrived = sample_end(part, i) <= length as u64;
                assert_eq!(part.arrived(length, i), arrived, "{name} {length}");
                assert_eq!(part.frame(prefix, i).is_some(), arrived, "{name} {length}");
                if arrived {
                  assert_eq!(part.frame(prefix, i), full_part.frame(&data, i));
                }
              }
            }
          }
          _ => panic!("{name} {length}: {}", outcome(prefix, None)),
        }
      }
    }
  }

  #[test]
  fn limits_counts_and_box_sizes() {
    let data = fixture("avis1_8_420.avif");
    // 3 samples of the one 'stsz' size, the last two past the end of the file: they have
    // no bytes (Chrome rejects the complete file)
    let per_chunk = box_at(&data, b"stsc") + 20;
    let image = parsed(&patch(&data, per_chunk, &3u32.to_be_bytes()), None);
    assert_eq!(image.color.len(), 3);
    assert!(image.color.frame(&data, 1).is_none());
    // more samples than CrabbyAvif allows: Chrome rejects it
    assert_eq!(
      outcome(&patch(&data, per_chunk, &2_592_001u32.to_be_bytes()), None),
      "rejected"
    );
    // more chunk offsets than the box holds
    let count = box_at(&data, b"stco") + 12;
    assert_eq!(outcome(&patch(&data, count, &[0xFF; 4]), None), "rejected");

    let s8 = fixture("s8_420.avif");
    // 'meta' smaller than its header, a child bigger than 'meta', a 64-bit size overflow
    assert_eq!(
      outcome(&patch(&s8, 32, &4u32.to_be_bytes()), None),
      "rejected"
    );
    let iinf = box_at(&s8, b"iinf");
    assert_eq!(
      outcome(&patch(&s8, iinf, &[0, 0, 0xFF, 0xFF]), None),
      "rejected"
    );
    let mut huge = s8[..32].to_vec();
    huge.extend_from_slice(b"\0\0\0\x01meta\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF");
    assert_eq!(outcome(&huge, None), "rejected");

    // 'iloc' extents of 0 bytes each: 65535 of them for one item
    let meta = |items: u16| {
      let mut iloc = vec![0; 6];
      iloc.extend_from_slice(&items.to_be_bytes());
      for item in 1..=items {
        iloc.extend_from_slice(&item.to_be_bytes());
        iloc.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
      }
      let mut meta = vec![0; 4];
      meta.extend(boxed(
        b"hdlr",
        b"\0\0\0\0\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0",
      ));
      meta.extend(boxed(b"iloc", &iloc));
      meta
    };
    let read = |data: &[u8]| {
      parse_meta(Reader {
        data,
        pos: 0,
        end: data.len(),
      })
      .is_some()
    };
    assert!(read(&meta(4)));
    assert!(!read(&meta(5)));
  }

  /// s8_420.avif with `count` 'ipma' entries (version 0, `flags`) in place of its own, and
  /// the item's offset moved by the size change
  fn s8_with_ipma(flags: u8, count: u32, entries: &[u8]) -> Vec<u8> {
    let s8 = fixture("s8_420.avif");
    let (meta, iloc, iprp, ipma) = (
      32,
      box_at(&s8, b"iloc"),
      box_at(&s8, b"iprp"),
      box_at(&s8, b"ipma"),
    );
    let payload = [&[0, 0, 0, flags][..], &count.to_be_bytes(), entries].concat();
    let ipma_box = boxed(b"ipma", &payload);
    let old = be32(&s8[ipma..]) as usize;
    let mut data = [&s8[..ipma], &ipma_box, &s8[ipma + old..]].concat();
    // the sizes of 'meta' and 'iprp', and the item's offset in 'iloc'
    for at in [meta, iprp, iloc + 22] {
      let value = be32(&data[at..]) as usize + ipma_box.len() - old;
      data[at..at + 4].copy_from_slice(&(value as u32).to_be_bytes());
    }
    data
  }

  #[test]
  fn borrows_item_property_associations() {
    let s8 = fixture("s8_420.avif");
    // item 1: ispe, pixi, essential av1C, colr
    let item = [0, 1, 4, 1, 2, 0x83, 4];
    assert_eq!(s8_with_ipma(0, 1, &item), s8);
    let original = parsed(&s8, None);
    let same_image = |data: &[u8]| {
      let image = parsed(data, None);
      assert_eq!(samples(data, &image.color), samples(&s8, &original.color));
      assert_eq!(image.nclx, original.nclx);
    };
    // 2-byte associations (flags 1). Rejected: an essential one to no property, and one past
    // the 4 properties.
    same_image(&s8_with_ipma(1, 1, &[0, 1, 4, 0, 1, 0, 2, 0x80, 3, 0, 4]));
    for extra in [[0x80, 0], [0, 5]] {
      let entries = [&[0, 1, 5, 0, 1, 0, 2, 0x80, 3, 0, 4][..], &extra].concat();
      assert_eq!(outcome(&s8_with_ipma(1, 1, &entries), None), "rejected");
    }
    assert_eq!(association(&[0x83]), (3, true));
    assert_eq!(association(&[0x7F]), (127, false));
    assert_eq!(association(&[0x80, 0x03]), (3, true));
    assert_eq!(association(&[0x7F, 0xFF]), (0x7FFF, false));

    // Items 2 to 65535 with 255 associations each to no property: 16.9 MB. Chrome decodes
    // the primary item (I420). The associations stay in the data: as lists they took 268 MB.
    let mut entries = item.to_vec();
    for id in 2..=u16::MAX {
      entries.extend_from_slice(&id.to_be_bytes());
      entries.push(255);
      entries.extend_from_slice(&[0; 255]);
    }
    let data = s8_with_ipma(0, 65535, &entries);
    same_image(&data);
    let meta = parse_meta(Reader {
      data: &data,
      pos: 40,
      end: 32 + be32(&data[32..]) as usize,
    })
    .expect("meta");
    assert_eq!(meta.associations.len(), 65535);
    let range = data.as_ptr_range();
    assert!(
      meta
        .associations
        .values()
        .all(|(associations, _)| range.contains(&associations.as_ptr()))
    );
  }

  #[test]
  fn reads_the_first_boxes_of_a_track_sample_entry() {
    // An 'av01' sample entry with 3000 unknown boxes, an alpha 'auxi', two 'av1C', a depth 'auxi',
    // 'irot' and 'imir'. A track reads the first box of each kind.
    let unknown = boxed(b"xxxx", &[]).repeat(1000);
    let auxi = |urn: &[u8]| boxed(b"auxi", &[&[0; 4], urn, &[0]].concat());
    let entry = [
      &[0; 78][..],
      &unknown,
      &auxi(ALPHA_URNS[0]),
      &unknown,
      &boxed(b"av1C", &[0x81, 0, 0x0c, 0]),
      &boxed(b"av1C", &[0x81, 0, 0x1c, 0]),
      &auxi(b"urn:depth"),
      &boxed(b"imir", &[1]),
      &boxed(b"irot", &[3]),
      &boxed(b"irot", &[0]),
      &unknown,
    ]
    .concat();
    let full = |kind: &[u8], body: &[u8]| boxed(kind, &[&[0; 4], body].concat());
    let stbl = [
      full(
        b"stsd",
        &[&1u32.to_be_bytes()[..], &boxed(b"av01", &entry)].concat(),
      ),
      // one chunk at 0 of one 10-byte sample
      full(b"stco", &[0, 0, 0, 1, 0, 0, 0, 0]),
      full(b"stsc", &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]),
      full(b"stsz", &[0, 0, 0, 10, 0, 0, 0, 1]),
    ]
    .concat();
    // track 1, 64x48
    let mut tkhd = vec![0; 80];
    tkhd[8..12].copy_from_slice(&1u32.to_be_bytes());
    tkhd[72..76].copy_from_slice(&(64u32 << 16).to_be_bytes());
    tkhd[76..80].copy_from_slice(&(48u32 << 16).to_be_bytes());
    let hdlr = full(b"hdlr", b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0");
    let mdia = [hdlr, boxed(b"minf", &boxed(b"stbl", &stbl))].concat();
    let trak = boxed(
      b"trak",
      &[full(b"tkhd", &tkhd), boxed(b"mdia", &mdia)].concat(),
    );
    let tracks = parse_moov(Reader {
      data: &trak,
      pos: 0,
      end: trak.len(),
    })
    .expect("tracks");
    let track = &tracks[0];
    let orientation = track.av01().map(|entry| entry.orientation);
    assert_eq!(
      orientation,
      Some(Orientation {
        rotation: 90,
        flip: true
      })
    );
    assert!(track.is_alpha());
    let Ok(samples) = track.samples(STREAM_SIZE_HINT) else {
      panic!("samples");
    };
    assert_eq!(samples.config, [0x81, 0, 0x0c, 0]);
    assert_eq!(samples.len(), 1);
  }

  #[test]
  fn survives_mutated_and_random_input() {
    // xorshift64
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      state
    };
    let exercise = |data: &[u8]| {
      for prefer_animation in [None, Some(false), Some(true)] {
        if let Ok(image) = parse(data, prefer_animation, STREAM_SIZE_HINT) {
          for part in [Some(&image.color), image.alpha.as_ref()]
            .into_iter()
            .flatten()
          {
            for i in 0..part.len().min(4) {
              let _ = (
                part.arrived(data.len(), i),
                part.frame(data, i),
                part.duration(i),
              );
            }
            assert!(part.frame(data, part.len()).is_none());
          }
        }
      }
    };
    for name in [
      "a8_420.avif",
      "idat8_420a.avif",
      "prog8_420.avif",
      "tables_panim8_420a.avif",
      "avis1_8_420.avif",
      "grid8_420.avif",
    ] {
      let data = fixture(name);
      let boxes = box_at(&data, b"mdat");
      for _ in 0..500 {
        let mut mutated = data.clone();
        for _ in 0..=next() % 4 {
          // mostly in the boxes before mdat
          let range = if next() % 4 == 0 { data.len() } else { boxes };
          mutated[next() as usize % range] = next() as u8;
        }
        exercise(&mutated);
      }
    }
    let ftyp = &fixture("s8_420.avif")[..32];
    for _ in 0..3000 {
      let mut data = if next() % 2 == 0 {
        ftyp.to_vec()
      } else {
        Vec::new()
      };
      data.extend((0..next() % 300).map(|_| next() as u8));
      exercise(&data);
    }
  }
}
