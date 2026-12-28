// Import types from standard.d.ts for use in index.d.ts
import type {
  VideoDecoderConfig,
  VideoEncoderConfig,
  AudioEncoderConfig,
  AudioDecoderConfig,
  VideoFrameBufferInit,
  EncodedVideoChunkInit,
  EncodedAudioChunkInit,
  AudioDataInit,
  VideoColorSpaceInit,
  ImageDecoderInit,
  BufferSource,
  AllowSharedBufferSource,
} from './standard'

// Re-export types from standard.d.ts
export {
  // Config types
  VideoDecoderConfig,
  VideoEncoderConfig,
  AudioEncoderConfig,
  AudioDecoderConfig,
  VideoFrameBufferInit,
  // Init types (used by constructors)
  EncodedVideoChunkInit,
  EncodedAudioChunkInit,
  AudioDataInit,
  VideoColorSpaceInit,
  ImageDecoderInit,
  // Buffer types
  BufferSource,
  AllowSharedBufferSource,
} from './standard'

/**
 * Interface for Canvas-like objects compatible with VideoFrame constructor.
 * Compatible with @napi-rs/canvas Canvas class.
 *
 * @napi-rs/canvas is an optional peer dependency. If installed, Canvas objects
 * can be used as VideoFrame sources. The Canvas pixel data is copied (RGBA format).
 */
export interface CanvasLike {
  readonly width: number
  readonly height: number
  /** Returns raw RGBA pixel data as a Buffer */
  data(): Uint8Array
}

/**
 * The colour space in a decoder config that a demuxer or an encoder gives out. Where TypeScript's `dom`
 * library is in use, this is the type of that library, so that the config fits the `configure()` of the
 * globals and other packages that are written for browsers. That type has fewer values: `pq`, `hlg`, `bt2020`
 * and others are missing there, although they come out.
 */
export type ColorSpaceOutput = typeof globalThis extends {
  onmessage: any
  VideoColorSpace: { prototype: { toJSON(): infer T } }
}
  ? T
  : VideoColorSpaceInit

// ============================================================================
// EventTarget Types
// ============================================================================

/** Options for addEventListener (W3C DOM spec) */
export interface AddEventListenerOptions {
  capture?: boolean
  once?: boolean
  passive?: boolean
  /** Removes the listener when it is aborted */
  signal?: AbortSignal
}

/** Options for removeEventListener (W3C DOM spec) */
export interface EventListenerOptions {
  capture?: boolean
}

// All codecs take the same options. These names are for code that uses them already.
export type AudioDecoderAddEventListenerOptions = AddEventListenerOptions
export type AudioDecoderEventListenerOptions = EventListenerOptions
export type AudioEncoderAddEventListenerOptions = AddEventListenerOptions
export type AudioEncoderEventListenerOptions = EventListenerOptions
export type VideoDecoderAddEventListenerOptions = AddEventListenerOptions
export type VideoDecoderEventListenerOptions = EventListenerOptions

// ============================================================================
// Codec Init Types
// ============================================================================

/** Init options for VideoEncoder */
export interface VideoEncoderInit {
  /** Output callback for encoded video chunks */
  output: (chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) => void
  /** Error callback */
  error: (error: DOMException) => void
}

/** Init options for VideoDecoder */
export interface VideoDecoderInit {
  /** Output callback for decoded video frames */
  output: (frame: VideoFrame) => void
  /** Error callback */
  error: (error: DOMException) => void
}

/** Init options for AudioEncoder */
export interface AudioEncoderInit {
  /** Output callback for encoded audio chunks */
  output: (chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadata) => void
  /** Error callback */
  error: (error: DOMException) => void
}

/** Init options for AudioDecoder */
export interface AudioDecoderInit {
  /** Output callback for decoded audio data */
  output: (data: AudioData) => void
  /** Error callback */
  error: (error: DOMException) => void
}

// ============================================================================
// Muxer/Demuxer Types
// ============================================================================

/** Demuxer state */
export type DemuxerState = 'unloaded' | 'ready' | 'demuxing' | 'ended' | 'failed' | 'closed'

/** Muxer state */
export type MuxerState = 'configuring' | 'muxing' | 'finalized' | 'failed' | 'closed'

/** Init options for Mp4Demuxer */
export interface Mp4DemuxerInit {
  /** Callback for video chunks. May return a Promise, see `demux()`. */
  videoOutput?: ((chunk: EncodedVideoChunk) => void) | ((chunk: EncodedVideoChunk) => Promise<void>)
  /** Callback for audio chunks. May return a Promise, see `demux()`. */
  audioOutput?: ((chunk: EncodedAudioChunk) => void) | ((chunk: EncodedAudioChunk) => Promise<void>)
  /** Error callback (required) */
  error: (error: Error) => void
}

/** Init options for WebMDemuxer */
export interface WebMDemuxerInit {
  /** Callback for video chunks. May return a Promise, see `demux()`. */
  videoOutput?: ((chunk: EncodedVideoChunk) => void) | ((chunk: EncodedVideoChunk) => Promise<void>)
  /** Callback for audio chunks. May return a Promise, see `demux()`. */
  audioOutput?: ((chunk: EncodedAudioChunk) => void) | ((chunk: EncodedAudioChunk) => Promise<void>)
  /** Error callback (required) */
  error: (error: Error) => void
}

/** Init options for MkvDemuxer */
export interface MkvDemuxerInit {
  /** Callback for video chunks. May return a Promise, see `demux()`. */
  videoOutput?: ((chunk: EncodedVideoChunk) => void) | ((chunk: EncodedVideoChunk) => Promise<void>)
  /** Callback for audio chunks. May return a Promise, see `demux()`. */
  audioOutput?: ((chunk: EncodedAudioChunk) => void) | ((chunk: EncodedAudioChunk) => Promise<void>)
  /** Error callback (required) */
  error: (error: Error) => void
}

/** Video track config for muxer */
export interface MuxerVideoTrackConfig {
  /** Codec string */
  codec: string
  /** Video width */
  width: number
  /** Video height */
  height: number
  /** Codec description (e.g., avcC for H.264) */
  description?: AllowSharedBufferSource
}

/** Audio track config for muxer */
export interface MuxerAudioTrackConfig {
  /** Codec string */
  codec: string
  /** Sample rate */
  sampleRate: number
  /** Number of channels */
  numberOfChannels: number
  /** Codec description */
  description?: AllowSharedBufferSource
}

// ============================================================================
// Async Iterator Types
// ============================================================================

/**
 * Chunk yielded by demuxer async iterator.
 *
 * Contains either a video or audio chunk. Use the `chunkType` property
 * to determine which type of chunk is present.
 *
 * @example
 * ```typescript
 * for await (const chunk of demuxer) {
 *   if (chunk.chunkType === 'video') {
 *     videoDecoder.decode(chunk.videoChunk)
 *   } else {
 *     audioDecoder.decode(chunk.audioChunk)
 *   }
 * }
 * ```
 */
export type DemuxerChunk =
  | {
      /** Type of chunk: 'video' */
      chunkType: 'video'
      /** Video chunk */
      videoChunk: EncodedVideoChunk
      /** Audio chunk (not present for video chunks) */
      audioChunk?: undefined
    }
  | {
      /** Type of chunk: 'audio' */
      chunkType: 'audio'
      /** Audio chunk */
      audioChunk: EncodedAudioChunk
      /** Video chunk (not present for audio chunks) */
      videoChunk?: undefined
    }

/**
 * Adds async iterator support to Mp4Demuxer.
 * Declaration merging allows using `for await...of` with the demuxer.
 */
export interface Mp4Demuxer {
  [Symbol.asyncIterator](): AsyncGenerator<DemuxerChunk, void, void>
}

/**
 * Adds async iterator support to WebMDemuxer.
 * Declaration merging allows using `for await...of` with the demuxer.
 */
export interface WebMDemuxer {
  [Symbol.asyncIterator](): AsyncGenerator<DemuxerChunk, void, void>
}

/**
 * Adds async iterator support to MkvDemuxer.
 * Declaration merging allows using `for await...of` with the demuxer.
 */
export interface MkvDemuxer {
  [Symbol.asyncIterator](): AsyncGenerator<DemuxerChunk, void, void>
}

/** The tracks of an image are in its list by their index, and can be iterated. */
export interface ImageTrackList {
  readonly [index: number]: ImageTrack
  [Symbol.iterator](): IterableIterator<ImageTrack>
}
