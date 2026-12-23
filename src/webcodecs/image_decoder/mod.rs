//! ImageDecoder - WebCodecs API implementation
//!
//! Provides image decoding functionality: GIF and BMP with the decoders that follow Chrome
//! (gif_decoder, bmp_decoder); PNG and WebP read and drawn like Chrome (apng, webp), each frame
//! decoded with FFmpeg; the other formats with FFmpeg.
//! See: <https://developer.mozilla.org/en-US/docs/Web/API/ImageDecoder>

mod avif;
mod bmp;
mod decode;
mod decoder;
mod failure;
mod ffmpeg;
mod frame_cache;
mod frames;
mod gif;
mod hooks;
mod init;
mod jpeg;
mod jpeg_stream;
mod jpeg_tries;
mod jxl;
mod pixels;
mod png;
mod promises;
mod read;
mod state;
mod stream;
#[cfg(test)]
mod testing;
mod tracks;
mod webp;

pub use decoder::ImageDecoder;
pub use init::{ImageDecodeOptions, ImageDecodeResult, ImageDecoderInit};
pub use tracks::{ImageTrack, ImageTrackList};
