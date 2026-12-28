/**
 * Standard WebCodecs type definitions
 * W3C WebCodecs Spec: https://w3c.github.io/webcodecs/
 *
 * These types match the W3C WebCodecs specification for interoperability.
 */

// ============================================================================
// BufferSource Types
// ============================================================================

/**
 * BufferSource per WebIDL spec - union of ArrayBuffer and ArrayBufferView
 */
export type BufferSource = ArrayBufferView | ArrayBuffer

/**
 * AllowSharedBufferSource per WebIDL spec - includes SharedArrayBuffer
 */
export type AllowSharedBufferSource = ArrayBuffer | SharedArrayBuffer | ArrayBufferView

// ============================================================================
// EncodedVideoChunk Types
// ============================================================================

/**
 * Type of encoded video chunk
 * @see https://w3c.github.io/webcodecs/#enumdef-encodedvideochunktype
 */
export type EncodedVideoChunkType = 'key' | 'delta'

/**
 * Init dictionary for EncodedVideoChunk constructor
 * @see https://w3c.github.io/webcodecs/#dictdef-encodedvideochunkinit
 */
export interface EncodedVideoChunkInit {
  /** Chunk type - 'key' for keyframes, 'delta' for dependent frames */
  type: EncodedVideoChunkType
  /** Timestamp in microseconds */
  timestamp: number
  /** Duration in microseconds (optional) */
  duration?: number
  /** Encoded video data */
  data: AllowSharedBufferSource
  /** ArrayBuffers to detach: the chunk copies its data, and these buffers become unusable */
  transfer?: ArrayBuffer[]
}

// ============================================================================
// EncodedAudioChunk Types
// ============================================================================

/**
 * Type of encoded audio chunk
 * @see https://w3c.github.io/webcodecs/#enumdef-encodedaudiochunktype
 */
export type EncodedAudioChunkType = 'key' | 'delta'

/**
 * Init dictionary for EncodedAudioChunk constructor
 * @see https://w3c.github.io/webcodecs/#dictdef-encodedaudiochunkinit
 */
export interface EncodedAudioChunkInit {
  /** Chunk type - 'key' for keyframes, 'delta' for dependent frames */
  type: EncodedAudioChunkType
  /** Timestamp in microseconds */
  timestamp: number
  /** Duration in microseconds (optional) */
  duration?: number
  /** Encoded audio data */
  data: AllowSharedBufferSource
  /** ArrayBuffers to detach: the chunk copies its data, and these buffers become unusable */
  transfer?: ArrayBuffer[]
}

// ============================================================================
// VideoEncoder Types
// ============================================================================

/**
 * Hardware acceleration preference
 * @see https://w3c.github.io/webcodecs/#enumdef-hardwareacceleration
 */
export type HardwareAcceleration = 'no-preference' | 'prefer-hardware' | 'prefer-software'

/**
 * Latency mode for encoding
 * @see https://w3c.github.io/webcodecs/#enumdef-latencymode
 */
export type LatencyMode = 'quality' | 'realtime'

/**
 * Bitrate mode for video encoding
 * @see https://w3c.github.io/webcodecs/#enumdef-videoencoderbitratemode
 */
export type VideoEncoderBitrateMode = 'constant' | 'variable' | 'quantizer'

/**
 * Alpha channel handling
 * @see https://w3c.github.io/webcodecs/#enumdef-alphaoption
 */
export type AlphaOption = 'discard' | 'keep'

/**
 * VideoEncoder configuration
 * @see https://w3c.github.io/webcodecs/#dictdef-videoencoderconfig
 */
export interface VideoEncoderConfig {
  /** Codec string (e.g., 'avc1.42001E', 'vp8', 'vp09.00.10.08') */
  codec: string
  /** Coded width in pixels */
  width: number
  /** Coded height in pixels */
  height: number
  /** Display width (optional, defaults to width) */
  displayWidth?: number
  /** Display height (optional, defaults to height) */
  displayHeight?: number
  /**
   * Target bitrate in bits per second. The default is 2 Mbit/s for 1280x720 at 30 fps, scaled by
   * the number of pixels and `framerate`, and at least 10 kbit/s.
   */
  bitrate?: number
  /**
   * Expected framerate, 30 by default. The software encoders keep the bitrate by the timestamps
   * of the frames, also when those come at another rate.
   */
  framerate?: number
  /** Hardware acceleration preference */
  hardwareAcceleration?: HardwareAcceleration
  /** Alpha channel handling */
  alpha?: AlphaOption
  /** Scalability mode (e.g., 'L1T1', 'L1T2') */
  scalabilityMode?: string
  /** Bitrate mode */
  bitrateMode?: VideoEncoderBitrateMode
  /**
   * 'realtime' encodes fast and evenly, for links that show each frame at once. 'quality', the
   * default, takes more time for better pictures at the same rate, as far as the encoder has a
   * choice, and places key frames on its own.
   */
  latencyMode?: LatencyMode
  /**
   * What the frames show, as the `contentHint` of a MediaStreamTrack: 'text' and 'detail' make
   * the software encoders of VP8, VP9 and AV1 use the tools and settings for screen content.
   * 'motion' and all other values stand for camera pictures.
   */
  contentHint?: string
  /** AVC-specific configuration */
  avc?: AvcEncoderConfig
  /** HEVC-specific configuration */
  hevc?: HevcEncoderConfig
}

/**
 * AVC (H.264) encoder configuration
 * @see https://w3c.github.io/webcodecs/avc_codec_registration.html
 */
export interface AvcEncoderConfig {
  /** Bitstream format */
  format?: 'avc' | 'annexb'
}

/**
 * HEVC (H.265) encoder configuration
 * @see https://w3c.github.io/webcodecs/hevc_codec_registration.html
 */
export interface HevcEncoderConfig {
  /** Bitstream format */
  format?: 'hevc' | 'annexb'
}

// ============================================================================
// VideoDecoder Types
// ============================================================================

/**
 * VideoDecoder configuration
 * @see https://w3c.github.io/webcodecs/#dictdef-videodecoderconfig
 */
export interface VideoDecoderConfig {
  /** Codec string */
  codec: string
  /** Coded width (optional for some codecs) */
  codedWidth?: number
  /** Coded height (optional for some codecs) */
  codedHeight?: number
  /** Display aspect width */
  displayAspectWidth?: number
  /** Display aspect height */
  displayAspectHeight?: number
  /** Color space information */
  colorSpace?: VideoColorSpaceInit
  /** Hardware acceleration preference */
  hardwareAcceleration?: HardwareAcceleration
  /** Optimize for latency */
  optimizeForLatency?: boolean
  /** Codec-specific description (e.g., avcC box for H.264) */
  description?: AllowSharedBufferSource
  /** Rotation in degrees clockwise (0, 90, 180, 270) - W3C WebCodecs spec */
  rotation?: number
  /** Horizontal flip - W3C WebCodecs spec */
  flip?: boolean
}

// ============================================================================
// AudioEncoder Types
// ============================================================================

/**
 * Bitrate mode for audio encoding
 * @see https://w3c.github.io/webcodecs/#enumdef-bitratemode
 */
export type BitrateMode = 'constant' | 'variable'

/**
 * AudioEncoder configuration
 * @see https://w3c.github.io/webcodecs/#dictdef-audioencoderconfig
 */
export interface AudioEncoderConfig {
  /** Codec string (e.g., 'opus', 'mp4a.40.2') */
  codec: string
  /** Sample rate in Hz */
  sampleRate: number
  /** Number of audio channels */
  numberOfChannels: number
  /** Target bitrate in bits per second */
  bitrate?: number
  /** Bitrate mode */
  bitrateMode?: BitrateMode
  /** Opus-specific configuration */
  opus?: OpusEncoderConfig
  /** AAC-specific configuration */
  aac?: AacEncoderConfig
  /** FLAC-specific configuration */
  flac?: FlacEncoderConfig
}

/**
 * Opus encoder configuration
 * @see https://w3c.github.io/webcodecs/opus_codec_registration.html
 */
export interface OpusEncoderConfig {
  /** Opus bitstream format */
  format?: 'opus' | 'ogg'
  /** Hint about the content */
  signal?: 'auto' | 'music' | 'voice'
  /** Opus application type */
  application?: 'voip' | 'audio' | 'lowdelay'
  /** Frame duration in microseconds */
  frameDuration?: number
  /** Complexity (0-10) */
  complexity?: number
  /** Use DTX (discontinuous transmission) */
  usedtx?: boolean
  /** Use in-band FEC */
  useinbandfec?: boolean
  /** Packet loss percentage hint */
  packetlossperc?: number
}

/**
 * AAC encoder configuration
 * @see https://w3c.github.io/webcodecs/aac_codec_registration.html
 */
export interface AacEncoderConfig {
  /** AAC format */
  format?: 'aac' | 'adts'
}

/**
 * FLAC encoder configuration
 * @see https://w3c.github.io/webcodecs/flac_codec_registration.html
 */
export interface FlacEncoderConfig {
  /** Samples per block; 0 lets the encoder choose */
  blockSize?: number
  /** Compression level (0-8) */
  compressLevel?: number
}

// ============================================================================
// AudioDecoder Types
// ============================================================================

/**
 * AudioDecoder configuration
 * @see https://w3c.github.io/webcodecs/#dictdef-audiodecoderconfig
 */
export interface AudioDecoderConfig {
  /** Codec string */
  codec: string
  /** Sample rate in Hz */
  sampleRate: number
  /** Number of audio channels */
  numberOfChannels: number
  /** Codec-specific description */
  description?: AllowSharedBufferSource
}

// ============================================================================
// VideoFrame Types
// ============================================================================

/**
 * Pixel format for video frames
 * @see https://w3c.github.io/webcodecs/#enumdef-videoframepixelformat
 */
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

/**
 * Layout information for a single plane
 * @see https://w3c.github.io/webcodecs/#dictdef-planelayout
 */
export interface PlaneLayout {
  /** Byte offset from the start of the buffer to the start of the plane */
  offset: number
  /** Number of bytes per row (stride) */
  stride: number
}

/**
 * DOMRectInit for specifying regions
 * @see https://drafts.fxtf.org/geometry/#dictdef-domrectinit
 */
export interface DOMRectInit {
  x?: number
  y?: number
  width?: number
  height?: number
}

/**
 * VideoFrame buffer init
 * @see https://w3c.github.io/webcodecs/#dictdef-videoframebufferinit
 */
export interface VideoFrameBufferInit {
  /** Pixel format */
  format: VideoPixelFormat
  /** Coded width */
  codedWidth: number
  /** Coded height */
  codedHeight: number
  /** Timestamp in microseconds */
  timestamp: number
  /** Duration in microseconds */
  duration?: number
  /** Layout for input planes (offset and stride per plane) */
  layout?: PlaneLayout[]
  /** Visible rect within the coded frame */
  visibleRect?: DOMRectInit
  /** Clockwise rotation in degrees that the picture is shown with: 0, 90, 180 or 270 */
  rotation?: number
  /** Whether the picture is shown mirrored, after the rotation */
  flip?: boolean
  /** Display width */
  displayWidth?: number
  /** Display height */
  displayHeight?: number
  /** Color space */
  colorSpace?: VideoColorSpaceInit
  /** ArrayBuffers to detach: the frame copies its data, and these buffers become unusable */
  transfer?: ArrayBuffer[]
}

// ============================================================================
// VideoColorSpace Types
// ============================================================================

/**
 * Color primaries
 * @see https://w3c.github.io/webcodecs/#enumdef-videocolorprimaries
 */
export type VideoColorPrimaries = 'bt709' | 'bt470bg' | 'smpte170m' | 'bt2020' | 'smpte432'

/**
 * Transfer characteristics
 * @see https://w3c.github.io/webcodecs/#enumdef-videotransfercharacteristics
 */
export type VideoTransferCharacteristics = 'bt709' | 'smpte170m' | 'iec61966-2-1' | 'linear' | 'pq' | 'hlg'

/**
 * Matrix coefficients
 * @see https://w3c.github.io/webcodecs/#enumdef-videomatrixcoefficients
 */
export type VideoMatrixCoefficients = 'rgb' | 'bt709' | 'bt470bg' | 'smpte170m' | 'bt2020-ncl'

/**
 * VideoColorSpace init dictionary
 * @see https://w3c.github.io/webcodecs/#dictdef-videocolorspaceinit
 */
export interface VideoColorSpaceInit {
  /** Color primaries */
  primaries?: VideoColorPrimaries | null
  /** Transfer characteristics */
  transfer?: VideoTransferCharacteristics | null
  /** Matrix coefficients */
  matrix?: VideoMatrixCoefficients | null
  /** Full range flag */
  fullRange?: boolean | null
}

// ============================================================================
// AudioData Types
// ============================================================================

/**
 * Audio sample format
 * @see https://w3c.github.io/webcodecs/#enumdef-audiosampleformat
 */
export type AudioSampleFormat = 'u8' | 's16' | 's32' | 'f32' | 'u8-planar' | 's16-planar' | 's32-planar' | 'f32-planar'

/**
 * AudioData init dictionary
 * @see https://w3c.github.io/webcodecs/#dictdef-audiodatainit
 */
export interface AudioDataInit {
  /** Sample format */
  format: AudioSampleFormat
  /** Sample rate in Hz */
  sampleRate: number
  /** Number of frames (samples per channel) */
  numberOfFrames: number
  /** Number of channels */
  numberOfChannels: number
  /** Timestamp in microseconds */
  timestamp: number
  /** Audio data */
  data: AllowSharedBufferSource
  /** ArrayBuffers to detach: the AudioData copies its data, and these buffers become unusable */
  transfer?: ArrayBuffer[]
}

// ============================================================================
// ImageDecoder Types
// ============================================================================

/**
 * ImageDecoder init dictionary
 * @see https://w3c.github.io/webcodecs/#dictdef-imagedecodeinit
 */
export interface ImageDecoderInit {
  /** The encoded image. A buffer is copied. */
  data: AllowSharedBufferSource | ReadableStream<Uint8Array>
  /** MIME type */
  type: string
  /**
   * `default`: the frames have the colour space that the image names, or sRGB. `none`: they have only the
   * matrix and the range of their YUV samples. No pixels are converted either way.
   */
  colorSpaceConversion?: 'none' | 'default'
  /**
   * With `desiredHeight`: a JPEG decodes at 1/8 to 8/8 of its size, the largest that has no more pixels than
   * desired, or 1/8. Other images keep their size, as in Chrome.
   */
  desiredWidth?: number
  /** See `desiredWidth` */
  desiredHeight?: number
  /** Whether the animation of an AVIF or its still picture is selected at first. Other images have one track. */
  preferAnimation?: boolean
  /** ArrayBuffers to detach: the decoder copies its data, and these buffers become unusable */
  transfer?: ArrayBuffer[]
}
