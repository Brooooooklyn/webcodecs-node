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

export type TypedArray =
  | Int8Array
  | Uint8Array
  | Uint8ClampedArray
  | Int16Array
  | Uint16Array
  | Int32Array
  | Uint32Array
  | Float32Array
  | Float64Array
  | BigInt64Array
  | BigUint64Array

/**
 * Which binding artifact the generated loader actually loaded: `'native'` for
 * a native addon, otherwise the `platformArchABI` of the WASI flavor. Every
 * flavor napi-rs can build is listed, because `NAPI_RS_NATIVE_LIBRARY_PATH`
 * can point the loader at a WASI artifact this package does not build itself.
 */
export declare const __napiBindingTarget: 'native' | 'wasm32-wasi' | 'wasm32-wasip1'

/**
 * AudioData - represents uncompressed audio data
 *
 * This is a WebCodecs-compliant AudioData implementation backed by FFmpeg.
 */
export declare class AudioData {
  /**
   * Create a new AudioData (W3C WebCodecs spec)
   * Per spec, the constructor takes a single init object containing all parameters including data
   */
  constructor(init: AudioDataInit)
  /** Get sample format */
  get format(): AudioSampleFormat | null
  /**
   * Get sample rate in Hz (W3C spec uses float)
   * Returns 0 after close per W3C spec
   */
  get sampleRate(): number
  /**
   * Get number of frames (samples per channel)
   * Returns 0 after close per W3C spec
   */
  get numberOfFrames(): number
  /**
   * Get number of channels
   * Returns 0 after close per W3C spec
   */
  get numberOfChannels(): number
  /**
   * Get duration in microseconds
   * Returns 0 after close per W3C spec
   */
  get duration(): number
  /**
   * Get timestamp in microseconds
   * Timestamp is preserved after close per W3C spec
   */
  get timestamp(): number
  /** Get whether this AudioData has been closed (package extension; not part of the W3C WebCodecs spec) */
  get closed(): boolean
  /**
   * Get the number of planes in this AudioData (package extension; not part of the W3C WebCodecs spec)
   * For interleaved formats: 1
   * For planar formats: numberOfChannels
   */
  get numberOfPlanes(): number
  /**
   * Get the buffer size required for copyTo (W3C WebCodecs spec)
   * Note: options is REQUIRED per spec
   */
  allocationSize(options: AudioDataCopyToOptions): number
  /**
   * Copy audio data to a buffer (W3C WebCodecs spec)
   * Note: Per spec, this is SYNCHRONOUS and returns undefined
   * Accepts AllowSharedBufferSource (any TypedArray, DataView, or ArrayBuffer)
   */
  copyTo(destination: AllowSharedBufferSource, options: AudioDataCopyToOptions): void
  /** Create a copy of this AudioData */
  clone(): AudioData
  /** Close and release resources */
  close(): void
}

/**
 * AudioDecoder - WebCodecs-compliant audio decoder
 *
 * Decodes EncodedAudioChunk objects into AudioData objects using FFmpeg.
 *
 * Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
 *
 * Example:
 * ```javascript
 * const decoder = new AudioDecoder({
 *   output: (data) => { console.log('decoded audio', data); },
 *   error: (e) => { console.error('error', e); }
 * });
 *
 * decoder.configure({
 *   codec: 'opus',
 *   sampleRate: 48000,
 *   numberOfChannels: 2
 * });
 *
 * decoder.decode(chunk);
 * await decoder.flush();
 * ```
 */
export declare class AudioDecoder {
  /**
   * Create a new AudioDecoder with init dictionary (per WebCodecs spec)
   *
   * @param init - Init dictionary containing output and error callbacks
   */
  constructor(init: { output: (data: AudioData) => void; error: (error: DOMException) => void })
  /** Get decoder state */
  get state(): CodecState
  /** Get number of pending decode operations (per WebCodecs spec) */
  get decodeQueueSize(): number
  /**
   * Set the dequeue event handler (per WebCodecs spec)
   *
   * The dequeue event fires when decodeQueueSize decreases,
   * allowing backpressure management.
   */
  set ondequeue(callback: ((event: Event) => unknown) | undefined | null)
  /** Get the dequeue event handler (per WebCodecs spec) */
  get ondequeue(): ((event: Event) => unknown) | null
  /**
   * Configure the decoder
   *
   * On a configured decoder, the audio of every chunk decoded before comes out before the new
   * config takes effect.
   */
  configure(config: AudioDecoderConfig): void
  /** Decode an encoded audio chunk */
  decode(chunk: EncodedAudioChunk): void
  /**
   * Flush the decoder
   * Returns a Promise that resolves when flushing is complete
   */
  flush(): Promise<void>
  /** Reset the decoder */
  reset(): void
  /** Close the decoder */
  close(): void
  /**
   * Check if a configuration is supported
   * Returns a Promise that resolves with support information
   *
   * W3C WebCodecs spec: Rejects with TypeError for invalid configs,
   * returns { supported: false } for valid but unsupported configs.
   */
  static isConfigSupported(config: AudioDecoderConfig): Promise<AudioDecoderSupport>
  /** Add an event listener for the specified event type */
  addEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: AddEventListenerOptions | boolean | undefined | null,
  ): void
  /** Remove an event listener for the specified event type */
  removeEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: EventListenerOptions | boolean | undefined | null,
  ): void
  /**
   * Dispatch an event to all registered listeners. A string stands for an event of that type.
   *
   * Returns false if a listener canceled the event.
   */
  dispatchEvent(event: Event | string): boolean
}

/**
 * AudioEncoder - WebCodecs-compliant audio encoder
 *
 * Encodes AudioData objects into EncodedAudioChunk objects using FFmpeg.
 *
 * Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
 *
 * Example:
 * ```javascript
 * const encoder = new AudioEncoder({
 *   output: (chunk, metadata) => { console.log('encoded chunk', chunk); },
 *   error: (e) => { console.error('error', e); }
 * });
 *
 * encoder.configure({
 *   codec: 'opus',
 *   sampleRate: 48000,
 *   numberOfChannels: 2
 * });
 *
 * encoder.encode(audioData);
 * await encoder.flush();
 * ```
 */
export declare class AudioEncoder {
  /**
   * Create a new AudioEncoder with init dictionary (per WebCodecs spec)
   *
   * @param init - Init dictionary containing output and error callbacks
   */
  constructor(init: {
    output: (chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadata) => void
    error: (error: DOMException) => void
  })
  /** Get encoder state */
  get state(): CodecState
  /** Get number of pending encode operations (per WebCodecs spec) */
  get encodeQueueSize(): number
  /**
   * Set the dequeue event handler (per WebCodecs spec)
   *
   * The dequeue event fires when encodeQueueSize decreases,
   * allowing backpressure management.
   */
  set ondequeue(callback: ((event: Event) => unknown) | undefined | null)
  /** Get the dequeue event handler (per WebCodecs spec) */
  get ondequeue(): ((event: Event) => unknown) | null
  /**
   * Configure the encoder
   *
   * On a configured encoder, the chunks of all audio encoded before come out before the new
   * config takes effect.
   */
  configure(config: AudioEncoderConfig): void
  /** Encode audio data */
  encode(data: AudioData): void
  /**
   * Flush the encoder
   * Returns a Promise that resolves when flushing is complete
   */
  flush(): Promise<void>
  /** Reset the encoder */
  reset(): void
  /** Close the encoder */
  close(): void
  /**
   * Check if a configuration is supported
   * Returns a Promise that resolves with support information
   *
   * W3C WebCodecs spec: Rejects with TypeError for invalid configs,
   * returns { supported: false } for valid but unsupported configs.
   */
  static isConfigSupported(config: AudioEncoderConfig): Promise<AudioEncoderSupport>
  /** Add an event listener for the specified event type */
  addEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: AddEventListenerOptions | boolean | undefined | null,
  ): void
  /** Remove an event listener for the specified event type */
  removeEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: EventListenerOptions | boolean | undefined | null,
  ): void
  /**
   * Dispatch an event to all registered listeners. A string stands for an event of that type.
   *
   * Returns false if a listener canceled the event.
   */
  dispatchEvent(event: Event | string): boolean
}

/**
 * DOMRectReadOnly - W3C WebCodecs spec compliant rect class
 * Used for codedRect and visibleRect properties
 */
export declare class DOMRectReadOnly {
  /**
   * Create a new DOMRectReadOnly
   *
   * Arguments convert like WebIDL `unrestricted double` (ToNumber), as in browsers.
   */
  constructor(
    x?: number | undefined | null,
    y?: number | undefined | null,
    width?: number | undefined | null,
    height?: number | undefined | null,
  )
  /** Create a DOMRectReadOnly from a DOMRectInit dictionary (Geometry Interfaces `fromRect`) */
  static fromRect(other?: DOMRectInit): DOMRectReadOnly
  /** X coordinate */
  get x(): number
  /** Y coordinate */
  get y(): number
  /** Width */
  get width(): number
  /** Height */
  get height(): number
  /** Top edge: min(y, y + height), NaN if either is NaN */
  get top(): number
  /** Right edge: max(x, x + width), NaN if either is NaN */
  get right(): number
  /** Bottom edge: max(y, y + height), NaN if either is NaN */
  get bottom(): number
  /** Left edge: min(x, x + width), NaN if either is NaN */
  get left(): number
  /** Convert to JSON (W3C spec uses toJSON) */
  toJSON(): DOMRectJSON
}

/**
 * EncodedAudioChunk - represents encoded audio data
 *
 * This is a WebCodecs-compliant EncodedAudioChunk implementation.
 */
export declare class EncodedAudioChunk {
  /** Create a new EncodedAudioChunk */
  constructor(init: EncodedAudioChunkInit)
  /** Get the chunk type */
  get type(): EncodedAudioChunkType
  /** Get the timestamp in microseconds */
  get timestamp(): number
  /** Get the duration in microseconds */
  get duration(): number | null
  /** Get the byte length of the encoded data */
  get byteLength(): number
  /**
   * Copy the encoded data to a BufferSource
   * W3C spec: throws TypeError if destination is too small
   */
  copyTo(destination: AllowSharedBufferSource): void
}

/**
 * EncodedVideoChunk - represents encoded video data
 *
 * This is a WebCodecs-compliant EncodedVideoChunk implementation.
 */
export declare class EncodedVideoChunk {
  /** Create a new EncodedVideoChunk */
  constructor(init: EncodedVideoChunkInit)
  /** Get the chunk type */
  get type(): EncodedVideoChunkType
  /** Get the timestamp in microseconds */
  get timestamp(): number
  /** Get the duration in microseconds */
  get duration(): number | null
  /** Get the byte length of the encoded data */
  get byteLength(): number
  /**
   * Copy the encoded data to a BufferSource
   * W3C spec: throws TypeError if destination is too small
   */
  copyTo(destination: AllowSharedBufferSource): void
}

/**
 * Decodes JPEG, PNG, WebP, GIF, BMP, AVIF and JPEG XL images, also animated ones, to VideoFrames.
 *
 * ```javascript
 * const decoder = new ImageDecoder({ data: imageBytes, type: 'image/png' })
 * const { image } = await decoder.decode()
 * ```
 */
export declare class ImageDecoder {
  /**
   * `data` is a BufferSource, which is copied, or a ReadableStream of Uint8Arrays, which is read
   * at once and kept without a limit. A stream that gives no more data does not keep the process
   * alive.
   */
  constructor(init: ImageDecoderInit)
  /** Whether all the data is here. False until the end of a stream. */
  get complete(): boolean
  /**
   * Resolves when all the data is here. Rejects with an AbortError when the decoder closes before,
   * and with a NotReadableError when the stream fails.
   */
  get completed(): Promise<void>
  /** The MIME type, in lower case */
  get type(): string
  /** The tracks of the image: always the same object */
  get tracks(): ImageTrackList
  /** Decode a frame of the selected track, the first one if not told otherwise */
  decode(options?: ImageDecodeOptions | undefined | null): Promise<ImageDecodeResult>
  /**
   * Reject the decode() calls that are pending with an AbortError, and drop the decoded frames.
   * The data and the tracks stay. Does nothing on a closed decoder.
   */
  reset(): void
  /**
   * Close the decoder: what is pending rejects with AbortError, and a ReadableStream that has not
   * ended is cancelled.
   */
  close(): void
  /** Whether the decoder is closed. An extension: neither the specification nor Chrome has it. */
  get closed(): boolean
  /** Whether images of a MIME type can be decoded */
  static isTypeSupported(mimeType: string): Promise<boolean>
}

/** A track of an image: a still picture, or an animation */
export declare class ImageTrack {
  /** Whether this track is animated */
  get animated(): boolean
  /** Number of frames in this track. Grows while the data of an animation arrives. */
  get frameCount(): number
  /** Number of times the animation repeats (Infinity for infinite) */
  get repetitionCount(): number
  /** Whether decode() decodes this track */
  get selected(): boolean
  /** Select this track, or none. Pending decode() calls then reject with an AbortError. */
  set selected(selected: boolean)
}

/** The tracks of an image. Empty until `ready` resolves, and once the decoder is closed. */
export declare class ImageTrackList {
  /** Number of tracks */
  get length(): number
  /** The track that decode() decodes, if any */
  get selectedTrack(): ImageTrack | null
  /** The index of the selected track, or -1 */
  get selectedIndex(): number
  /** Resolves when the tracks are known */
  get ready(): Promise<void>
  /**
   * The same as `tracks[index]`, but null for an index without a track. An extension: neither the
   * specification nor Chrome has it.
   */
  item(index: number): ImageTrack | null
}

/**
 * MKV Demuxer for reading encoded video and audio from Matroska container
 *
 * MKV supports almost any video and audio codec. WebM files are Matroska
 * files, so this reads them too.
 */
export declare class MkvDemuxer {
  /** Create a demuxer. It reads nothing before `load()` or `loadBuffer()`. */
  constructor(init: MkvDemuxerInit)
  /**
   * Load a file
   *
   * `path` is always the name of a local file. It is never read as a URL.
   */
  load(path: string): Promise<void>
  /**
   * Load a file that is already in memory
   *
   * The bytes are copied when this is called, so the caller may reuse,
   * detach or resize the buffer afterwards.
   */
  loadBuffer(data: Uint8Array): Promise<void>
  /** Get all tracks */
  get tracks(): Array<DemuxerTrackInfo>
  /**
   * When the last video or audio ends, in microseconds from zero. `null` when the file does not
   * say it.
   */
  get duration(): number | null
  /** Get video decoder configuration for the selected video track */
  get videoDecoderConfig(): DemuxerVideoDecoderConfig | null
  /** Get audio decoder configuration for the selected audio track */
  get audioDecoderConfig(): DemuxerAudioDecoderConfig | null
  /** Select a video track by index */
  selectVideoTrack(trackIndex: number): void
  /** Select an audio track by index */
  selectAudioTrack(trackIndex: number): void
  /**
   * Start demuxing packets
   *
   * If count is specified, reads up to that many packets.
   * Otherwise, reads all packets until end of stream.
   *
   * Each chunk is passed on after the output callback has returned for the one
   * before. A callback that needs longer can return a promise: when 64 of
   * them are pending, no more chunks come until one is settled. A
   * promise that is rejected ends demuxing with an error, like an exception.
   */
  demux(count?: number | undefined | null): void
  /**
   * Demux packets asynchronously (awaitable version of demux)
   *
   * If count is specified, reads up to that many packets.
   * Otherwise, reads all packets until end of stream.
   * Returns a Promise that resolves when all chunks were passed to the
   * output callbacks. It does not wait for promises that these returned.
   *
   * This method is useful when you want to wait for demuxing to finish
   * before proceeding with other operations.
   *
   * Note: For streaming use cases, prefer the async iterator pattern:
   * `for await (const chunk of demuxer) { ... }`
   */
  demuxAsync(count?: number | undefined | null): Promise<void>
  /**
   * Seek to a timestamp in microseconds
   *
   * The next chunk of the video track is the last key frame that is shown at or before it.
   */
  seek(timestampUs: number): void
  /** Close the demuxer and release resources */
  close(): void
  /**
   * The state: `"unloaded"`, `"ready"`, `"demuxing"`, `"ended"`, `"failed"` or `"closed"`
   *
   * After an error of FFmpeg it is `"failed"`: `demux()`, `demuxAsync()`, `seek()` and the
   * async iterator report that error again, and only `close()` is of use.
   */
  get state(): DemuxerState
}

/**
 * MKV Muxer for combining encoded video and audio into Matroska container
 *
 * MKV (Matroska) supports virtually all video and audio codecs.
 *
 * Usage:
 * ```javascript
 * const muxer = new MkvMuxer();
 * muxer.addVideoTrack({ codec: 'avc1.420028', width: 1920, height: 1080 });
 * muxer.addAudioTrack({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 });
 *
 * // Add the chunks of a VideoEncoder and an AudioEncoder as they are, with their metadata
 * const encoder = new VideoEncoder({
 *   output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata),
 *   error: console.error,
 * });
 * // configure() and encode() with both, then flush() them
 *
 * // Finalize and get MKV data
 * const mkvData = muxer.finalize();
 * ```
 */
export declare class MkvMuxer {
  /** Create a muxer. Its tracks come first, then the chunks. */
  constructor(options?: MkvMuxerOptions | undefined | null)
  /**
   * Add a video track to the muxer
   *
   * Must be called before adding any chunks.
   */
  addVideoTrack(config: MkvVideoTrackConfig): void
  /**
   * Add an audio track to the muxer
   *
   * Must be called before adding any chunks.
   */
  addAudioTrack(config: MkvAudioTrackConfig): void
  /**
   * Add an encoded video chunk to the muxer
   *
   * Chunks come in decode order, as from a VideoEncoder's output callback.
   * Pass the metadata of that callback too: the decoderConfig of the first
   * chunk brings the codec description and the colour space.
   */
  addVideoChunk(chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadataJs | undefined | null): void
  /**
   * Add an encoded audio chunk to the muxer
   *
   * The chunk and its metadata come from an AudioEncoder's output callback.
   */
  addAudioChunk(chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadataJs | undefined | null): void
  /**
   * Write everything that was added so far
   *
   * Only needed in streaming mode, to read it at once: this ends the
   * fragment (MP4) or cluster (WebM and Matroska), which otherwise takes
   * about a second of media. The file header is written by then, so a
   * track without a chunk has to have its description in the track config.
   */
  flush(): void
  /**
   * Finalize the muxer and return the file
   *
   * After calling this, no more chunks can be added.
   * In streaming mode the result is empty, and `read()` returns the rest.
   */
  finalize(): Uint8Array
  /**
   * Read available data from streaming buffer (streaming mode only)
   *
   * Returns available data, or null if no data is ready yet.
   * Returns empty Uint8Array when streaming is finished. After a failure, returns what
   * was written before it, then throws the error of the failure.
   */
  read(): Uint8Array | null
  /** Check if muxer is in streaming mode */
  get isStreaming(): boolean
  /** Check if streaming is finished (streaming mode only) */
  get isFinished(): boolean
  /**
   * Close the muxer and release resources
   *
   * This is called automatically when the muxer is garbage collected,
   * but can be called explicitly to release resources early.
   */
  close(): void
  /**
   * The current state of the muxer: 'configuring', 'muxing', 'finalized', 'closed', or
   * 'failed' after an error that broke the file. All methods except close() then throw
   * this error. Other errors only refuse a chunk, and the muxer goes on.
   */
  get state(): MuxerState
}

/**
 * MP4 Demuxer for reading encoded video and audio from MP4 container
 *
 * Usage:
 * ```javascript
 * const demuxer = new Mp4Demuxer({
 *   videoOutput: (chunk) => videoDecoder.decode(chunk),
 *   audioOutput: (chunk) => audioDecoder.decode(chunk),
 *   error: (err) => console.error(err)
 * });
 *
 * await demuxer.load('./video.mp4');
 *
 * // Get decoder configs
 * const videoConfig = demuxer.videoDecoderConfig;
 * const audioConfig = demuxer.audioDecoderConfig;
 *
 * // Configure decoders
 * videoDecoder.configure(videoConfig);
 * audioDecoder.configure(audioConfig);
 *
 * // Start demuxing
 * demuxer.demux();
 *
 * // Seek to 5 seconds
 * demuxer.seek(5_000_000);
 *
 * demuxer.close();
 * ```
 */
export declare class Mp4Demuxer {
  /** Create a demuxer. It reads nothing before `load()` or `loadBuffer()`. */
  constructor(init: Mp4DemuxerInit)
  /**
   * Load a file
   *
   * `path` is always the name of a local file. It is never read as a URL.
   */
  load(path: string): Promise<void>
  /**
   * Load a file that is already in memory
   *
   * The bytes are copied when this is called, so the caller may reuse,
   * detach or resize the buffer afterwards.
   */
  loadBuffer(data: Uint8Array): Promise<void>
  /** Get all tracks */
  get tracks(): Array<DemuxerTrackInfo>
  /**
   * When the last video or audio ends, in microseconds from zero. `null` when the file does not
   * say it.
   */
  get duration(): number | null
  /** Get video decoder configuration for the selected video track */
  get videoDecoderConfig(): DemuxerVideoDecoderConfig | null
  /** Get audio decoder configuration for the selected audio track */
  get audioDecoderConfig(): DemuxerAudioDecoderConfig | null
  /** Select a video track by index */
  selectVideoTrack(trackIndex: number): void
  /** Select an audio track by index */
  selectAudioTrack(trackIndex: number): void
  /**
   * Start demuxing packets
   *
   * If count is specified, reads up to that many packets.
   * Otherwise, reads all packets until end of stream.
   *
   * Each chunk is passed on after the output callback has returned for the one
   * before. A callback that needs longer can return a promise: when 64 of
   * them are pending, no more chunks come until one is settled. A
   * promise that is rejected ends demuxing with an error, like an exception.
   */
  demux(count?: number | undefined | null): void
  /**
   * Demux packets asynchronously (awaitable version of demux)
   *
   * If count is specified, reads up to that many packets.
   * Otherwise, reads all packets until end of stream.
   * Returns a Promise that resolves when all chunks were passed to the
   * output callbacks. It does not wait for promises that these returned.
   *
   * This method is useful when you want to wait for demuxing to finish
   * before proceeding with other operations.
   *
   * Note: For streaming use cases, prefer the async iterator pattern:
   * `for await (const chunk of demuxer) { ... }`
   */
  demuxAsync(count?: number | undefined | null): Promise<void>
  /**
   * Seek to a timestamp in microseconds
   *
   * The next chunk of the video track is the last key frame that is shown at or before it.
   */
  seek(timestampUs: number): void
  /** Close the demuxer and release resources */
  close(): void
  /**
   * The state: `"unloaded"`, `"ready"`, `"demuxing"`, `"ended"`, `"failed"` or `"closed"`
   *
   * After an error of FFmpeg it is `"failed"`: `demux()`, `demuxAsync()`, `seek()` and the
   * async iterator report that error again, and only `close()` is of use.
   */
  get state(): DemuxerState
}

/**
 * MP4 Muxer for combining encoded video and audio into MP4 container
 *
 * Usage:
 * ```javascript
 * const muxer = new Mp4Muxer({ fastStart: true });
 * muxer.addVideoTrack({ codec: 'avc1.420028', width: 1920, height: 1080 });
 * muxer.addAudioTrack({ codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: 2 });
 *
 * // Add the chunks of a VideoEncoder and an AudioEncoder as they are, with their metadata
 * const encoder = new VideoEncoder({
 *   output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata),
 *   error: console.error,
 * });
 * // configure() and encode() with both, then flush() them
 *
 * // Finalize and get MP4 data
 * const mp4Data = muxer.finalize();
 * ```
 */
export declare class Mp4Muxer {
  /** Create a muxer. Its tracks come first, then the chunks. */
  constructor(options?: Mp4MuxerOptions | undefined | null)
  /**
   * Add a video track to the muxer
   *
   * Must be called before adding any chunks.
   */
  addVideoTrack(config: Mp4VideoTrackConfig): void
  /**
   * Add an audio track to the muxer
   *
   * Must be called before adding any chunks.
   */
  addAudioTrack(config: Mp4AudioTrackConfig): void
  /**
   * Add an encoded video chunk to the muxer
   *
   * Chunks come in decode order, as from a VideoEncoder's output callback.
   * Pass the metadata of that callback too: the decoderConfig of the first
   * chunk brings the codec description and the colour space.
   */
  addVideoChunk(chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadataJs | undefined | null): void
  /**
   * Add an encoded audio chunk to the muxer
   *
   * The chunk and its metadata come from an AudioEncoder's output callback.
   */
  addAudioChunk(chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadataJs | undefined | null): void
  /**
   * Write everything that was added so far
   *
   * Only needed in streaming mode, to read it at once: this ends the
   * fragment (MP4) or cluster (WebM and Matroska), which otherwise takes
   * about a second of media. The file header is written by then, so a
   * track without a chunk has to have its description in the track config.
   */
  flush(): void
  /**
   * Finalize the muxer and return the file
   *
   * After calling this, no more chunks can be added.
   * In streaming mode the result is empty, and `read()` returns the rest.
   */
  finalize(): Uint8Array
  /**
   * Read available data from streaming buffer (streaming mode only)
   *
   * Returns available data, or null if no data is ready yet.
   * Returns empty Uint8Array when streaming is finished. After a failure, returns what
   * was written before it, then throws the error of the failure.
   */
  read(): Uint8Array | null
  /** Check if muxer is in streaming mode */
  get isStreaming(): boolean
  /** Check if streaming is finished (streaming mode only) */
  get isFinished(): boolean
  /**
   * Close the muxer and release resources
   *
   * This is called automatically when the muxer is garbage collected,
   * but can be called explicitly to release resources early.
   */
  close(): void
  /**
   * The current state of the muxer: 'configuring', 'muxing', 'finalized', 'closed', or
   * 'failed' after an error that broke the file. All methods except close() then throw
   * this error. Other errors only refuse a chunk, and the muxer goes on.
   */
  get state(): MuxerState
}

/** Video color space parameters (WebCodecs spec) - as a class per spec */
export declare class VideoColorSpace {
  /** Create a new VideoColorSpace */
  constructor(init?: VideoColorSpaceInit | undefined | null)
  /** Get color primaries */
  get primaries(): VideoColorPrimaries | null
  /** Get transfer characteristics */
  get transfer(): VideoTransferCharacteristics | null
  /** Get matrix coefficients */
  get matrix(): VideoMatrixCoefficients | null
  /** Get full range flag */
  get fullRange(): boolean | null
  /**
   * Convert to JSON-compatible object (W3C spec uses toJSON)
   *
   * Per W3C spec, toJSON() returns explicit null for unset fields.
   */
  toJSON(): VideoColorSpaceInit
}

/**
 * VideoDecoder - WebCodecs-compliant video decoder
 *
 * Decodes EncodedVideoChunk objects into VideoFrame objects using FFmpeg.
 *
 * Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
 *
 * Example:
 * ```javascript
 * const decoder = new VideoDecoder({
 *   output: (frame) => { console.log('decoded frame', frame); },
 *   error: (e) => { console.error('error', e); }
 * });
 *
 * decoder.configure({
 *   codec: 'avc1.42001E'
 * });
 *
 * decoder.decode(chunk);
 * await decoder.flush();
 * ```
 */
export declare class VideoDecoder {
  /**
   * Create a new VideoDecoder with init dictionary (per WebCodecs spec)
   *
   * @param init - Init dictionary containing output and error callbacks
   */
  constructor(init: { output: (frame: VideoFrame) => void; error: (error: DOMException) => void })
  /** Get decoder state */
  get state(): CodecState
  /** Get number of pending decode operations (per WebCodecs spec) */
  get decodeQueueSize(): number
  /**
   * Set the dequeue event handler (per WebCodecs spec)
   *
   * The dequeue event fires when decodeQueueSize decreases,
   * allowing backpressure management.
   */
  set ondequeue(callback: ((event: Event) => unknown) | undefined | null)
  /** Get the dequeue event handler (per WebCodecs spec) */
  get ondequeue(): ((event: Event) => unknown) | null
  /**
   * Configure the decoder
   *
   * On a configured decoder, the frames of every chunk decoded before come out before the new
   * config takes effect.
   *
   * `hardwareAcceleration: 'prefer-hardware'` uses the platform's decoder where there is one, and
   * software otherwise. `'no-preference'` uses software.
   */
  configure(config: VideoDecoderConfig): void
  /** Decode an encoded video chunk */
  decode(chunk: EncodedVideoChunk): void
  /**
   * Flush the decoder
   * Returns a Promise that resolves when flushing is complete
   */
  flush(): Promise<void>
  /** Reset the decoder */
  reset(): void
  /** Close the decoder */
  close(): void
  /**
   * Check if a configuration is supported
   * Returns a Promise that resolves with support information
   *
   * W3C WebCodecs spec: Rejects with TypeError for invalid configs,
   * returns { supported: false } for valid but unsupported configs.
   */
  static isConfigSupported(config: VideoDecoderConfig): Promise<VideoDecoderSupport>
  /** Add an event listener for the specified event type */
  addEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: AddEventListenerOptions | boolean | undefined | null,
  ): void
  /** Remove an event listener for the specified event type */
  removeEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: EventListenerOptions | boolean | undefined | null,
  ): void
  /**
   * Dispatch an event to all registered listeners. A string stands for an event of that type.
   *
   * Returns false if a listener canceled the event.
   */
  dispatchEvent(event: Event | string): boolean
}

/**
 * VideoEncoder - WebCodecs-compliant video encoder
 *
 * Encodes VideoFrame objects into EncodedVideoChunk objects using FFmpeg.
 *
 * Per the WebCodecs spec, the constructor takes an init dictionary with callbacks.
 *
 * Example:
 * ```javascript
 * const encoder = new VideoEncoder({
 *   output: (chunk, metadata) => { console.log('encoded chunk', chunk); },
 *   error: (e) => { console.error('error', e); }
 * });
 *
 * encoder.configure({
 *   codec: 'avc1.640028',
 *   width: 1920,
 *   height: 1080,
 *   bitrate: 5_000_000
 * });
 *
 * encoder.encode(frame);
 * await encoder.flush();
 * ```
 */
export declare class VideoEncoder {
  /**
   * Create a new VideoEncoder with init dictionary (per WebCodecs spec)
   *
   * @param init - Init dictionary containing output and error callbacks
   */
  constructor(init: {
    output: (chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) => void
    error: (error: DOMException) => void
  })
  /** Get encoder state */
  get state(): CodecState
  /** Get number of pending encode operations (per WebCodecs spec) */
  get encodeQueueSize(): number
  /**
   * Set the dequeue event handler (per WebCodecs spec)
   *
   * The dequeue event fires when encodeQueueSize decreases,
   * allowing backpressure management.
   */
  set ondequeue(callback: ((event: Event) => unknown) | undefined | null)
  /** Get the dequeue event handler (per WebCodecs spec) */
  get ondequeue(): ((event: Event) => unknown) | null
  /**
   * Configure the encoder
   *
   * On a configured encoder, the chunks of every frame encoded before come out before the new
   * config takes effect. If only `bitrate` or `framerate` change, encoders that can do so take
   * them without a key frame.
   */
  configure(config: VideoEncoderConfig): void
  /** Encode a frame */
  encode(frame: VideoFrame, options?: VideoEncoderEncodeOptions | undefined | null): void
  /**
   * Flush the encoder
   * Returns a Promise that resolves when flushing is complete
   */
  flush(): Promise<void>
  /** Reset the encoder */
  reset(): void
  /** Close the encoder */
  close(): void
  /** Add an event listener for the specified event type */
  addEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: AddEventListenerOptions | boolean | undefined | null,
  ): void
  /** Remove an event listener for the specified event type */
  removeEventListener(
    eventType: string,
    callback: ((event: Event) => unknown) | { handleEvent(event: Event): unknown } | null | undefined,
    options?: EventListenerOptions | boolean | undefined | null,
  ): void
  /**
   * Dispatch an event to all registered listeners. A string stands for an event of that type.
   *
   * Returns false if a listener canceled the event.
   */
  dispatchEvent(event: Event | string): boolean
  /**
   * Check if a configuration is supported
   * Returns a Promise that resolves with support information
   *
   * W3C WebCodecs spec: Rejects with TypeError for invalid configs,
   * returns { supported: false } for valid but unsupported configs.
   */
  static isConfigSupported(config: VideoEncoderConfig): Promise<VideoEncoderSupport>
}

/**
 * VideoFrame - represents a frame of video
 *
 * This is a WebCodecs-compliant VideoFrame implementation backed by FFmpeg.
 */
export declare class VideoFrame {
  /**
   * Create a new VideoFrame from buffer data, another VideoFrame, or a Canvas (W3C WebCodecs spec)
   *
   * Constructor forms per W3C spec:
   * 1. `new VideoFrame(data, init)` - from BufferSource with VideoFrameBufferInit
   * 2. `new VideoFrame(source, init?)` - from another VideoFrame with optional VideoFrameInit
   * 3. `new VideoFrame(canvas, init)` - from @napi-rs/canvas Canvas (requires timestamp in init)
   */
  constructor(source: VideoFrame | AllowSharedBufferSource | CanvasLike, init?: VideoFrameBufferInit | VideoFrameInit)
  /** Get the pixel format */
  get format(): VideoPixelFormat | null
  /** Get the coded width in pixels (returns 0 when closed per W3C spec) */
  get codedWidth(): number
  /** Get the coded height in pixels (returns 0 when closed per W3C spec) */
  get codedHeight(): number
  /** Get the display width in pixels (returns 0 when closed per W3C spec) */
  get displayWidth(): number
  /** Get the display height in pixels (returns 0 when closed per W3C spec) */
  get displayHeight(): number
  /**
   * Get the coded rect (the region containing valid pixel data)
   * Returns DOMRectReadOnly per W3C WebCodecs spec
   * Returns null after the resource is closed.
   */
  get codedRect(): DOMRectReadOnly | null
  /**
   * Get the visible rect (the region of coded data that should be displayed)
   * Returns DOMRectReadOnly per W3C WebCodecs spec
   * Returns null after the resource is closed.
   */
  get visibleRect(): DOMRectReadOnly | null
  /**
   * Get the presentation timestamp in microseconds
   * Per W3C spec: "The timestamp getter steps are to return [[timestamp]]"
   * The timestamp is preserved even after close() - only resource reference is cleared
   */
  get timestamp(): number
  /**
   * Get the duration in microseconds
   * Per W3C spec: "The duration getter steps are to return [[duration]]"
   * The duration is preserved even after close() - only resource reference is cleared
   */
  get duration(): number | null
  /** Get the color space parameters */
  get colorSpace(): VideoColorSpace
  /** Get whether this VideoFrame has been closed (package extension; not part of the W3C WebCodecs spec) */
  get closed(): boolean
  /**
   * Get the number of planes in this VideoFrame (package extension; not part of the W3C WebCodecs spec)
   * The number depends on the pixel format:
   * - RGBA, RGBX, BGRA, BGRX (and opaque RGBA16Float): 1 plane
   * - NV12, NV21: 2 planes
   * - I420, I422, I444, I420P10, I422P10, I444P10, I420P12, I422P12, I444P12: 3 planes
   * - I420A, I422A, I444A, I420AP10, I422AP10, I444AP10: 4 planes
   */
  get numberOfPlanes(): number
  /**
   * Get the rotation in degrees clockwise (0, 90, 180, 270) - W3C WebCodecs spec
   * Returns 0 after close (Close VideoFrame resets [[rotation]]).
   */
  get rotation(): number
  /**
   * Get whether horizontal flip is applied - W3C WebCodecs spec
   * Returns false after close (Close VideoFrame resets [[flip]]).
   */
  get flip(): boolean
  /**
   * Get the metadata associated with this VideoFrame - W3C WebCodecs spec
   * Currently returns an empty metadata object as members are defined in the registry
   */
  metadata(): VideoFrameMetadata
  /** Calculate the allocation size needed for copyTo */
  allocationSize(options?: VideoFrameCopyToOptions | undefined | null): number
  /**
   * Copy frame data to an ArrayBuffer, SharedArrayBuffer, TypedArray or DataView
   *
   * Returns a Promise that resolves with an array of PlaneLayout objects.
   * Options can specify target format and rect for cropped copy.
   * Like Chrome, the bytes are written before this call returns.
   */
  copyTo(
    destination: AllowSharedBufferSource,
    options?: VideoFrameCopyToOptions | undefined | null,
  ): Promise<PlaneLayout[]>
  /**
   * Clone this VideoFrame
   *
   * The new VideoFrame shares the pixels with this one, so nothing is copied. Each of the two
   * needs its own close().
   */
  clone(): VideoFrame
  /**
   * Close and release resources
   * Per W3C spec "Close VideoFrame" algorithm:
   * 1. Assign null to frame's [[resource reference]]
   * 2. Assign true to frame's [[Detached]]
   * Note: timestamp and duration remain accessible after close; rotation becomes 0,
   * flip false, codedRect and visibleRect null, every colorSpace field becomes null,
   * and callbacks registered with registerVideoFrameCloseObserver run synchronously.
   */
  close(): void
}

/**
 * WebM Demuxer for reading encoded video and audio from WebM container
 *
 * WebM typically contains VP8, VP9, or AV1 video with Opus or Vorbis audio.
 */
export declare class WebMDemuxer {
  /** Create a demuxer. It reads nothing before `load()` or `loadBuffer()`. */
  constructor(init: WebMDemuxerInit)
  /**
   * Load a file
   *
   * `path` is always the name of a local file. It is never read as a URL.
   */
  load(path: string): Promise<void>
  /**
   * Load a file that is already in memory
   *
   * The bytes are copied when this is called, so the caller may reuse,
   * detach or resize the buffer afterwards.
   */
  loadBuffer(data: Uint8Array): Promise<void>
  /** Get all tracks */
  get tracks(): Array<DemuxerTrackInfo>
  /**
   * When the last video or audio ends, in microseconds from zero. `null` when the file does not
   * say it.
   */
  get duration(): number | null
  /** Get video decoder configuration for the selected video track */
  get videoDecoderConfig(): DemuxerVideoDecoderConfig | null
  /** Get audio decoder configuration for the selected audio track */
  get audioDecoderConfig(): DemuxerAudioDecoderConfig | null
  /** Select a video track by index */
  selectVideoTrack(trackIndex: number): void
  /** Select an audio track by index */
  selectAudioTrack(trackIndex: number): void
  /**
   * Start demuxing packets
   *
   * If count is specified, reads up to that many packets.
   * Otherwise, reads all packets until end of stream.
   *
   * Each chunk is passed on after the output callback has returned for the one
   * before. A callback that needs longer can return a promise: when 64 of
   * them are pending, no more chunks come until one is settled. A
   * promise that is rejected ends demuxing with an error, like an exception.
   */
  demux(count?: number | undefined | null): void
  /**
   * Demux packets asynchronously (awaitable version of demux)
   *
   * If count is specified, reads up to that many packets.
   * Otherwise, reads all packets until end of stream.
   * Returns a Promise that resolves when all chunks were passed to the
   * output callbacks. It does not wait for promises that these returned.
   *
   * This method is useful when you want to wait for demuxing to finish
   * before proceeding with other operations.
   *
   * Note: For streaming use cases, prefer the async iterator pattern:
   * `for await (const chunk of demuxer) { ... }`
   */
  demuxAsync(count?: number | undefined | null): Promise<void>
  /**
   * Seek to a timestamp in microseconds
   *
   * The next chunk of the video track is the last key frame that is shown at or before it.
   */
  seek(timestampUs: number): void
  /** Close the demuxer and release resources */
  close(): void
  /**
   * The state: `"unloaded"`, `"ready"`, `"demuxing"`, `"ended"`, `"failed"` or `"closed"`
   *
   * After an error of FFmpeg it is `"failed"`: `demux()`, `demuxAsync()`, `seek()` and the
   * async iterator report that error again, and only `close()` is of use.
   */
  get state(): DemuxerState
}

/**
 * WebM Muxer for combining encoded video and audio into WebM container
 *
 * WebM supports VP8, VP9, AV1 video codecs and Opus, Vorbis audio codecs.
 *
 * Usage:
 * ```javascript
 * const muxer = new WebMMuxer();
 * muxer.addVideoTrack({ codec: 'vp09.00.10.08', width: 1920, height: 1080 });
 * muxer.addAudioTrack({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 });
 *
 * // Add the chunks of a VideoEncoder and an AudioEncoder as they are, with their metadata
 * const encoder = new VideoEncoder({
 *   output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata),
 *   error: console.error,
 * });
 * // configure() and encode() with both, then flush() them
 *
 * // Finalize and get WebM data
 * const webmData = muxer.finalize();
 * ```
 */
export declare class WebMMuxer {
  /** Create a muxer. Its tracks come first, then the chunks. */
  constructor(options?: WebMMuxerOptions | undefined | null)
  /**
   * Add a video track to the muxer
   *
   * Must be called before adding any chunks.
   */
  addVideoTrack(config: WebMVideoTrackConfig): void
  /**
   * Add an audio track to the muxer
   *
   * Must be called before adding any chunks.
   */
  addAudioTrack(config: WebMAudioTrackConfig): void
  /**
   * Add an encoded video chunk to the muxer
   *
   * Chunks come in decode order, as from a VideoEncoder's output callback.
   * Pass the metadata of that callback too: the decoderConfig of the first
   * chunk brings the codec description and the colour space.
   */
  addVideoChunk(chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadataJs | undefined | null): void
  /**
   * Add an encoded audio chunk to the muxer
   *
   * The chunk and its metadata come from an AudioEncoder's output callback.
   */
  addAudioChunk(chunk: EncodedAudioChunk, metadata?: EncodedAudioChunkMetadataJs | undefined | null): void
  /**
   * Write everything that was added so far
   *
   * Only needed in streaming mode, to read it at once: this ends the
   * fragment (MP4) or cluster (WebM and Matroska), which otherwise takes
   * about a second of media. The file header is written by then, so a
   * track without a chunk has to have its description in the track config.
   */
  flush(): void
  /**
   * Finalize the muxer and return the file
   *
   * After calling this, no more chunks can be added.
   * In streaming mode the result is empty, and `read()` returns the rest.
   */
  finalize(): Uint8Array
  /**
   * Read available data from streaming buffer (streaming mode only)
   *
   * Returns available data, or null if no data is ready yet.
   * Returns empty Uint8Array when streaming is finished. After a failure, returns what
   * was written before it, then throws the error of the failure.
   */
  read(): Uint8Array | null
  /** Check if muxer is in streaming mode */
  get isStreaming(): boolean
  /** Check if streaming is finished (streaming mode only) */
  get isFinished(): boolean
  /**
   * Close the muxer and release resources
   *
   * This is called automatically when the muxer is garbage collected,
   * but can be called explicitly to release resources early.
   */
  close(): void
  /**
   * The current state of the muxer: 'configuring', 'muxing', 'finalized', 'closed', or
   * 'failed' after an error that broke the file. All methods except close() then throw
   * this error. Other errors only refuse a chunk, and the muxer goes on.
   */
  get state(): MuxerState
}

/** AAC bitstream format (W3C WebCodecs AAC Registration) */
export type AacBitstreamFormat = 'aac' | 'adts'

/** AAC encoder configuration (W3C WebCodecs AAC Registration) */
export interface AacEncoderConfig {
  /** Bitstream format (default: "aac") */
  format?: AacBitstreamFormat
}

/**
 * Alpha channel handling option (W3C WebCodecs spec)
 * Default is "discard" per spec
 */
export type AlphaOption = 'keep' | 'discard'

/** Options for copyTo operation */
export interface AudioDataCopyToOptions {
  /** The index of the audio plane to copy */
  planeIndex: number
  /** The offset in frames to start copying from (optional) */
  frameOffset?: number
  /** The number of frames to copy (optional, defaults to all remaining) */
  frameCount?: number
  /** Target format for conversion (optional) */
  format?: AudioSampleFormat
}

/** JavaScript-facing audio decoder config type */
export interface AudioDecoderConfigJs {
  /** Codec string */
  codec?: string
  /** Sample rate */
  sampleRate?: number
  /** Number of channels */
  numberOfChannels?: number
  /** Codec-specific description */
  description?: AllowSharedBufferSource
}

/** Decoder configuration output (for passing to decoder) */
export interface AudioDecoderConfigOutput {
  /** Codec string */
  codec: string
  /** Codec description (e.g., AudioSpecificConfig for AAC) - Uint8Array per spec */
  description?: Uint8Array
  /** Number of channels */
  numberOfChannels: number
  /** Sample rate - W3C spec uses float */
  sampleRate: number
}

/** Audio decoder support information */
export interface AudioDecoderSupport {
  /** The configuration that was tested */
  config: AudioDecoderConfig
  /** Whether the configuration is supported */
  supported: boolean
}

/** Encode options for audio */
export interface AudioEncoderEncodeOptions {}

/** Audio encoder support information */
export interface AudioEncoderSupport {
  /** The configuration that was tested */
  config: AudioEncoderConfig
  /** Whether the configuration is supported */
  supported: boolean
}

/** Audio sample format (WebCodecs spec) */
export type AudioSampleFormat = 'u8' | 's16' | 's32' | 'f32' | 'u8-planar' | 's16-planar' | 's32-planar' | 'f32-planar'

/** AVC (H.264) bitstream format (W3C WebCodecs AVC Registration) */
export type AvcBitstreamFormat = 'avc' | 'annexb'

/** AVC (H.264) encoder configuration (W3C WebCodecs AVC Registration) */
export interface AvcEncoderConfig {
  /** Bitstream format (default: "avc") */
  format?: AvcBitstreamFormat
}

/** Bitrate mode for audio encoding (W3C WebCodecs spec) */
export type BitrateMode = 'variable' | 'constant'

/** Encoder state per WebCodecs spec */
export type CodecState = 'unconfigured' | 'configured' | 'closed'

/** `ImageDecoderInit.colorSpaceConversion` */
export type ColorSpaceConversion = 'default' | 'none'

/**
 * Native image-consumer interop: copies the half-float bits of an RGBA16Float frame into a new
 * `Uint16Array`. Returns the whole coded image; `visibleRect` is ignored. Throws a TypeError if
 * `frame` is not a VideoFrame, InvalidStateError if it is closed, and NotSupportedError if it does
 * not hold an RGBA16Float image.
 */
export declare function copyVideoFrameRGBA16Float(frame: VideoFrame): Uint16Array

/** Native canvas-provider interop, separate from the browser VideoFrame interface. */
export declare function createVideoFrameFromRGBA16Float(
  data: Uint16Array,
  init: Omit<VideoFrameBufferInit, 'format' | 'layout' | 'transfer'> & {
    rotation?: number
    flip?: boolean
    alpha?: 'keep' | 'discard'
  },
): VideoFrame

/** Audio decoder configuration exposed to JavaScript */
export interface DemuxerAudioDecoderConfig {
  /** Codec string */
  codec: string
  /** Sample rate */
  sampleRate: number
  /** Number of channels */
  numberOfChannels: number
  /** Codec-specific description data */
  description?: Uint8Array
}

/** Track information exposed to JavaScript */
export interface DemuxerTrackInfo {
  /** Track index */
  index: number
  /** Track type. Chunks only come from the video and audio tracks. */
  trackType: 'video' | 'audio' | 'subtitle' | 'data'
  /** Codec string (WebCodecs format) */
  codec: string
  /**
   * When the track ends, in microseconds from zero, if the file says it. WebM and MKV only say when
   * the whole file ends.
   */
  duration?: number
  /** Coded width (video only, and only when it is known) */
  codedWidth?: number
  /** Coded height (video only, and only when it is known) */
  codedHeight?: number
  /** Sample rate (audio only) */
  sampleRate?: number
  /** Number of channels (audio only) */
  numberOfChannels?: number
}

/** Video decoder configuration exposed to JavaScript */
export interface DemuxerVideoDecoderConfig {
  /** Codec string */
  codec: string
  /**
   * Coded width. Missing, like codedHeight, when nothing tells the size: that is the case for
   * some codecs that VideoDecoder does not support.
   */
  codedWidth?: number
  /** Coded height */
  codedHeight?: number
  /** Codec-specific description data (avcC/hvcC) */
  description?: Uint8Array
  /** Colour space, when the container or the bitstream says it */
  colorSpace?: ColorSpaceOutput
  /**
   * With displayAspectHeight the ratio in which a picture is shown, before it is rotated. Only
   * there when the pixels are not square, or when only the container says that they are.
   */
  displayAspectWidth?: number
  /** See displayAspectWidth */
  displayAspectHeight?: number
  /** Clockwise rotation in degrees that the pictures are shown with: 90, 180 or 270 */
  rotation?: number
  /** `true` when the pictures are shown mirrored, after the rotation */
  flip?: boolean
}

/** DOMRectInit for specifying regions */
export interface DOMRectInit {
  x?: number
  y?: number
  width?: number
  height?: number
}

/** Result of DOMRectReadOnly.toJSON() */
export interface DOMRectJSON {
  x: number
  y: number
  width: number
  height: number
  top: number
  right: number
  bottom: number
  left: number
}

/** Output callback metadata for audio */
export interface EncodedAudioChunkMetadata {
  /** Decoder configuration for this chunk */
  decoderConfig?: AudioDecoderConfigOutput
}

/** JavaScript-facing metadata type for audio chunks */
export interface EncodedAudioChunkMetadataJs {
  /** Decoder configuration from encoder */
  decoderConfig?: AudioDecoderConfigJs
}

/** Type of encoded audio chunk */
export type EncodedAudioChunkType = 'key' | 'delta'

/** Output callback metadata per WebCodecs spec */
export interface EncodedVideoChunkMetadata {
  /** Decoder configuration for this chunk (only present for keyframes) */
  decoderConfig?: VideoDecoderConfigOutput
  /** SVC metadata (temporal layer info) */
  svc?: SvcOutputMetadata
  /**
   * The alpha plane of a VP8 or VP9 chunk, as an encoded picture of the same codec (when the
   * alpha option is "keep")
   */
  alphaSideData?: Uint8Array
}

/** JavaScript-facing metadata type for video chunks */
export interface EncodedVideoChunkMetadataJs {
  /** Decoder configuration from encoder */
  decoderConfig?: VideoDecoderConfigJs
  /** SVC output metadata */
  svc?: SvcOutputMetadataJs
  /**
   * The encoded alpha plane of a VP8 or VP9 chunk, which WebM and MKV files
   * have next to the picture (BlockAdditions).
   */
  alphaSideData?: AllowSharedBufferSource
}

/** Type of encoded video chunk */
export type EncodedVideoChunkType = 'key' | 'delta'

/** FLAC encoder configuration (W3C WebCodecs FLAC Registration) */
export interface FlacEncoderConfig {
  /** Block size (0 = auto, default: 0) */
  blockSize?: number
  /** Compression level 0-8 (default: 5) */
  compressLevel?: number
}

/** Get available hardware accelerators (only those that can be used) */
export declare function getAvailableHardwareAccelerators(): Array<string>

/**
 * Get list of all known hardware accelerators and their availability
 *
 * "available" means that the device opens. Some of them are only reported:
 * VideoEncoder and VideoDecoder do not use "dxva2", "vdpau" and "vulkan".
 */
export declare function getHardwareAccelerators(): Array<HardwareAccelerator>

/**
 * Get the preferred hardware accelerator for the current platform
 *
 * The first available one that "prefer-hardware" makes a VideoDecoder try, or
 * else a VideoEncoder. The two have the same order, except that on Windows
 * decoders start with Direct3D and encoders with the interface of the GPU's
 * vendor.
 */
export declare function getPreferredHardwareAccelerator(): string | null

/** Hardware acceleration preference (W3C WebCodecs spec) */
export type HardwareAcceleration = 'no-preference' | 'prefer-hardware' | 'prefer-software'

/** Hardware accelerator information */
export interface HardwareAccelerator {
  /** Internal name (e.g., "videotoolbox", "cuda", "vaapi") */
  name: string
  /** Human-readable description */
  description: string
  /** Whether this accelerator is available on this system */
  available: boolean
}

/** HEVC (H.265) bitstream format (W3C WebCodecs HEVC Registration) */
export type HevcBitstreamFormat = 'hevc' | 'annexb'

/** HEVC (H.265) encoder configuration (W3C WebCodecs HEVC Registration) */
export interface HevcEncoderConfig {
  /** Bitstream format (default: "hevc") */
  format?: HevcBitstreamFormat
}

/** HEVC sample-entry override for the MP4 muxer */
export type HevcSampleEntryJs = 'hvc1' | 'hev1'

/** Image decode options */
export interface ImageDecodeOptions {
  /** Which frame of an animation, 0 if not given */
  frameIndex?: number
  /** Has no effect: every frame is complete, also with `false` */
  completeFramesOnly?: boolean
}

/** Image decode result */
export interface ImageDecodeResult {
  /** The decoded image as a VideoFrame */
  image: VideoFrame
  /** Whether the image is fully decoded */
  complete: boolean
}

/** Check if a specific hardware accelerator is available */
export declare function isHardwareAcceleratorAvailable(name: string): boolean

/** Latency mode for video encoding (W3C WebCodecs spec) */
export type LatencyMode = 'quality' | 'realtime'

/** Audio track configuration for MKV muxer */
export interface MkvAudioTrackConfig {
  /** Codec string (e.g., "mp4a.40.2", "opus", "flac", "vorbis", "ac-3") */
  codec: string
  /** Sample rate in Hz */
  sampleRate: number
  /** Number of audio channels */
  numberOfChannels: number
  /**
   * Codec-specific description data
   * Default: that of the decoderConfig that comes with the first chunk
   */
  description?: AllowSharedBufferSource
}

/** MKV muxer options */
export interface MkvMuxerOptions {
  /**
   * Write from start to end, without duration and index (Cues), as for a
   * live stream
   */
  live?: boolean
  /** Enable streaming output mode */
  streaming?: StreamingMuxerOptions
}

/** Video track configuration for MKV muxer */
export interface MkvVideoTrackConfig {
  /** Codec string (e.g., "avc1.42001E", "hev1.1.6.L93.B0", "vp09.00.10.08", "av01.0.04M.08") */
  codec: string
  /** Video width in pixels */
  width: number
  /** Video height in pixels */
  height: number
  /** Frame rate (frames per second) */
  framerate?: number
  /**
   * Codec-specific description data
   * Default: that of the decoderConfig that comes with the first chunk
   */
  description?: AllowSharedBufferSource
  /** Whether the video has alpha channel (VP8 and VP9) */
  alpha?: boolean
}

/** Audio track configuration for MP4 muxer */
export interface Mp4AudioTrackConfig {
  /** Codec string (e.g., "mp4a.40.2" for AAC-LC, "opus") */
  codec: string
  /** Sample rate in Hz */
  sampleRate: number
  /** Number of audio channels */
  numberOfChannels: number
  /**
   * Codec-specific description data (esds for AAC, etc.)
   * Default: that of the decoderConfig that comes with the first chunk
   */
  description?: AllowSharedBufferSource
}

/** MP4 muxer options */
export interface Mp4MuxerOptions {
  /**
   * Move moov atom to beginning for better streaming (default: false)
   * Note: Not compatible with streaming output mode
   */
  fastStart?: boolean
  /**
   * Write the media data in fragments. One ends before each key frame, and
   * in streaming output mode also after about a second.
   * Required for streaming output mode
   */
  fragmented?: boolean
  /** Enable streaming output mode */
  streaming?: StreamingMuxerOptions
}

/** Video track configuration for MP4 muxer */
export interface Mp4VideoTrackConfig {
  /** Codec string (e.g., "avc1.42001E", "hev1.1.6.L93.B0", "av01.0.04M.08") */
  codec: string
  /** Video width in pixels */
  width: number
  /** Video height in pixels */
  height: number
  /**
   * Frame rate (frames per second). All frames of a constant rate are then
   * equally long. Without it, timestamps come out 6 microseconds off at most,
   * and the longest time between two frames is 6 hours. With 0 they are exact
   * to the microsecond, and it is 35 minutes.
   */
  framerate?: number
  /**
   * Codec-specific description data (avcC/hvcC/av1C from encoder metadata)
   * Default: that of the decoderConfig that comes with the first chunk
   */
  description?: AllowSharedBufferSource
  /**
   * HEVC sample-entry override. Default picks "hvc1" when the hvcC
   * description is well-formed, single-layer, and complete; "hev1" permits
   * in-band parameter sets (e.g. remuxing hev1 streams with parameter-set
   * updates); "hvc1" forces the tag and requires a qualifying description.
   */
  sampleEntry?: HevcSampleEntryJs
}

/** Opus application mode (W3C WebCodecs Opus Registration) */
export type OpusApplication = 'voip' | 'audio' | 'lowdelay'

/** Opus bitstream format (W3C WebCodecs Opus Registration) */
export type OpusBitstreamFormat = 'opus' | 'ogg'

/** Opus encoder configuration (W3C WebCodecs Opus Registration) */
export interface OpusEncoderConfig {
  /** Application mode (default: "audio") */
  application?: OpusApplication
  /** Encoder complexity 0-10 (default: 5 mobile, 9 desktop) */
  complexity?: number
  /** Bitstream format (default: "opus") */
  format?: OpusBitstreamFormat
  /**
   * Frame duration in microseconds (default: 20000)
   * Note: W3C spec uses unsigned long long, but NAPI-RS uses f64 for JS compatibility
   */
  frameDuration?: number
  /** Expected packet loss percentage 0-100 (default: 0) */
  packetlossperc?: number
  /** Signal type hint (default: "auto") */
  signal?: OpusSignal
  /** Enable DTX (default: false) */
  usedtx?: boolean
  /** Enable in-band FEC (default: false) */
  useinbandfec?: boolean
}

/** Opus signal type hint (W3C WebCodecs Opus Registration) */
export type OpusSignal = 'auto' | 'music' | 'voice'

/** Layout information for a single plane per WebCodecs spec */
export interface PlaneLayout {
  /** Byte offset from the start of the buffer to the start of the plane */
  offset: number
  /** Number of bytes per row (stride) */
  stride: number
}

/** predefined RGB target color spaces. */
export type PredefinedColorSpace = 'srgb' | 'display-p3'

/** Native image consumers subscribe to explicit close without changing the browser interface. */
export declare function registerVideoFrameCloseObserver(frame: VideoFrame, callback: () => void): void

/**
 * Reset all hardware fallback state.
 *
 * This clears all failure counts, re-enables hardware acceleration, and
 * forgets which hardware was not there, so that it is looked for again.
 * Useful for:
 * - Test isolation (call in beforeEach)
 * - Error recovery after fixing hardware issues
 * - Manual reset by users
 */
export declare function resetHardwareFallbackState(): void

/** Streaming mode options for muxers */
export interface StreamingMuxerOptions {
  /**
   * Maximum bytes returned by each streaming read (default: 256KB).
   * Muxer writes are queued without blocking the JavaScript consumer.
   */
  bufferCapacity?: number
}

/** SVC (Scalable Video Coding) output metadata (W3C WebCodecs spec) */
export interface SvcOutputMetadata {
  /** Temporal layer ID for this frame */
  temporalLayerId?: number
}

/** JavaScript-facing SVC metadata */
export interface SvcOutputMetadataJs {
  /** Temporal layer ID */
  temporalLayerId?: number
}

/** Video color primaries (W3C WebCodecs spec) */
export type VideoColorPrimaries = 'bt709' | 'bt470bg' | 'smpte170m' | 'bt2020' | 'smpte432'

/** JavaScript-facing decoder config type */
export interface VideoDecoderConfigJs {
  /** Codec string */
  codec?: string
  /** Codec-specific description */
  description?: AllowSharedBufferSource
  /** Coded width */
  codedWidth?: number
  /** Coded height */
  codedHeight?: number
  /** Colour space, written into the container when this comes with the first chunk */
  colorSpace?: VideoColorSpaceInit
  /**
   * With displayAspectHeight the ratio in which the pictures are shown, before they are rotated.
   * Written into the container when this comes with the first chunk.
   */
  displayAspectWidth?: number
  /** See displayAspectWidth */
  displayAspectHeight?: number
  /**
   * Clockwise rotation in degrees (0, 90, 180, 270) that the pictures are shown with, written into
   * the container when this comes with the first chunk
   */
  rotation?: number
  /** Whether the pictures are shown mirrored, after the rotation. Written like that. */
  flip?: boolean
}

/** Decoder configuration output (for passing to decoder) */
export interface VideoDecoderConfigOutput {
  /** Codec string */
  codec: string
  /** Coded height */
  codedHeight?: number
  /** Coded width */
  codedWidth?: number
  /** Color space information for the video content */
  colorSpace?: ColorSpaceOutput
  /** Codec description (e.g., avcC for H.264) - Uint8Array per spec */
  description?: Uint8Array
  /** Display aspect height (for non-square pixels) */
  displayAspectHeight?: number
  /** Display aspect width (for non-square pixels) */
  displayAspectWidth?: number
  /** Horizontal flip per W3C spec */
  flip?: boolean
  /** Rotation in degrees clockwise (0, 90, 180, 270) per W3C spec */
  rotation?: number
}

/** Result of isConfigSupported per WebCodecs spec */
export interface VideoDecoderSupport {
  /** The configuration that was checked */
  config: VideoDecoderConfig
  /** Whether the configuration is supported */
  supported: boolean
}

/** Bitrate mode for video encoding (W3C WebCodecs spec) */
export type VideoEncoderBitrateMode = 'variable' | 'constant' | 'quantizer'

/** Encode options per WebCodecs spec */
export interface VideoEncoderEncodeOptions {
  /** Force this frame to be a keyframe */
  keyFrame?: boolean
  /** AVC (H.264) codec-specific options */
  avc?: VideoEncoderEncodeOptionsForAvc
  /** HEVC (H.265) codec-specific options */
  hevc?: VideoEncoderEncodeOptionsForHevc
  /** VP9 codec-specific options */
  vp9?: VideoEncoderEncodeOptionsForVp9
  /** AV1 codec-specific options */
  av1?: VideoEncoderEncodeOptionsForAv1
}

/** AV1 encode options (W3C WebCodecs AV1 Registration) */
export interface VideoEncoderEncodeOptionsForAv1 {
  /** Per-frame quantizer (0-255, lower = higher quality) */
  quantizer?: number
}

/** AVC (H.264) encode options (W3C WebCodecs AVC Registration) */
export interface VideoEncoderEncodeOptionsForAvc {
  /** Per-frame quantizer (0-51, lower = higher quality) */
  quantizer?: number
}

/** HEVC (H.265) encode options (W3C WebCodecs HEVC Registration) */
export interface VideoEncoderEncodeOptionsForHevc {
  /** Per-frame quantizer (0-51, lower = higher quality) */
  quantizer?: number
}

/** VP9 encode options (W3C WebCodecs VP9 Registration) */
export interface VideoEncoderEncodeOptionsForVp9 {
  /** Per-frame quantizer (0-255, lower = higher quality) */
  quantizer?: number
}

/** Result of isConfigSupported per WebCodecs spec */
export interface VideoEncoderSupport {
  /** The configuration that was checked */
  config: VideoEncoderConfig
  /** Whether the configuration is supported */
  supported: boolean
}

/** options for copyTo operation. */
export interface VideoFrameCopyToOptions {
  /** target RGB color space. */
  colorSpace?: PredefinedColorSpace
  /** Target pixel format (for format conversion) */
  format?: VideoPixelFormat
  /** The part of the coded area to copy, instead of `visibleRect` */
  rect?: DOMRectInit
  /** Layout for output planes */
  layout?: Array<PlaneLayout>
}

/** Options for creating a VideoFrame from an image source (VideoFrameInit per spec) */
export interface VideoFrameInit {
  /** Timestamp in microseconds (optional when creating from another VideoFrame; required when creating from a Canvas) */
  timestamp?: number
  /** Duration in microseconds (optional) */
  duration?: number
  /** Alpha handling: "keep" (default) or "discard" */
  alpha?: AlphaOption
  /** Visible rect (optional) */
  visibleRect?: DOMRectInit
  /** Rotation in degrees clockwise (0, 90, 180, 270) - default 0 */
  rotation?: number
  /** Horizontal flip - default false */
  flip?: boolean
  /** Display width (optional) */
  displayWidth?: number
  /** Display height (optional) */
  displayHeight?: number
  /** Metadata associated with the frame */
  metadata?: VideoFrameMetadata
}

/**
 * VideoFrameMetadata - metadata associated with a VideoFrame (W3C spec)
 * Members defined in VideoFrame Metadata Registry - currently empty per spec
 */
export interface VideoFrameMetadata {}

/** Rectangle for specifying a region */
export interface VideoFrameRect {
  x: number
  y: number
  width: number
  height: number
}

/** Video matrix coefficients (W3C WebCodecs spec) */
export type VideoMatrixCoefficients = 'rgb' | 'bt709' | 'bt470bg' | 'smpte170m' | 'bt2020-ncl'

/** Video pixel format (WebCodecs spec) */
export type VideoPixelFormat =
  | 'I420'
  | 'I420A'
  | 'I422'
  | 'I422A'
  | 'I444'
  | 'I444A'
  | 'I420P10'
  | 'I420AP10'
  | 'I422P10'
  | 'I422AP10'
  | 'I444P10'
  | 'I444AP10'
  | 'I420P12'
  | 'I422P12'
  | 'I444P12'
  | 'NV12'
  | 'NV21'
  | 'RGBA'
  | 'RGBX'
  | 'BGRA'
  | 'BGRX'

/** Video transfer characteristics (W3C WebCodecs spec) */
export type VideoTransferCharacteristics = 'bt709' | 'smpte170m' | 'iec61966-2-1' | 'linear' | 'pq' | 'hlg'

/** Audio track configuration for WebM muxer */
export interface WebMAudioTrackConfig {
  /** Codec string (e.g., "opus", "vorbis") */
  codec: string
  /** Sample rate in Hz */
  sampleRate: number
  /** Number of audio channels */
  numberOfChannels: number
  /**
   * Codec-specific description data
   * Default: that of the decoderConfig that comes with the first chunk
   */
  description?: AllowSharedBufferSource
}

/** WebM muxer options */
export interface WebMMuxerOptions {
  /**
   * Write from start to end, without duration and index (Cues), as for a
   * live stream
   */
  live?: boolean
  /** Enable streaming output mode */
  streaming?: StreamingMuxerOptions
}

/** Video track configuration for WebM muxer */
export interface WebMVideoTrackConfig {
  /** Codec string (e.g., "vp8", "vp09.00.10.08", "av01.0.04M.08") */
  codec: string
  /** Video width in pixels */
  width: number
  /** Video height in pixels */
  height: number
  /** Frame rate (frames per second) */
  framerate?: number
  /**
   * Codec-specific description data
   * Default: that of the decoderConfig that comes with the first chunk
   */
  description?: AllowSharedBufferSource
  /** Whether the video has alpha channel (VP8 and VP9) */
  alpha?: boolean
}
