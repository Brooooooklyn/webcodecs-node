//! ImageDecoder - WebCodecs API implementation
//!
//! A read of the data (`read`) finds the tracks and the structure of the image, and decodes nothing.
//! A decode() decodes the frame that it asks for (`frames`), and the decoder keeps some of them
//! (`frame_cache`).
//!
//! GIF, BMP and JPEG have decoders that follow Chrome (gif_decoder, bmp_decoder, codec::jpeg).
//! PNG, WebP, AVIF and JPEG XL are read, and drawn, like Chrome (apng, webp, avif, jxl), and FFmpeg
//! decodes their pictures.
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
