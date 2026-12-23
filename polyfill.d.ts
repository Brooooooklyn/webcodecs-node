// The globals of WebCodecs, with the names that lib.dom.d.ts gives them. Where that library is in use,
// its own declarations count, as for the globals of @types/node: the interfaces here are then empty,
// and the variables have the type that they have there. All classes are in it since TypeScript 5.8.
//
// Its type aliases, such as VideoPixelFormat, cannot be declared twice. Without lib.dom.d.ts they
// are imported from '@napi-rs/webcodecs'.

type WebCodecs = typeof import('./index')
type Global<T> = typeof globalThis extends { onmessage: any } ? {} : T

type _VideoEncoder = Global<import('./index').VideoEncoder>
type _VideoDecoder = Global<import('./index').VideoDecoder>
type _AudioEncoder = Global<import('./index').AudioEncoder>
type _AudioDecoder = Global<import('./index').AudioDecoder>
type _VideoFrame = Global<import('./index').VideoFrame>
type _AudioData = Global<import('./index').AudioData>
type _EncodedVideoChunk = Global<import('./index').EncodedVideoChunk>
type _EncodedAudioChunk = Global<import('./index').EncodedAudioChunk>
type _ImageDecoder = Global<import('./index').ImageDecoder>
type _VideoColorSpace = Global<import('./index').VideoColorSpace>
type _ImageTrack = Global<import('./index').ImageTrack>
type _ImageTrackList = Global<import('./index').ImageTrackList>
type _DOMRectReadOnly = Global<import('./index').DOMRectReadOnly>

type _AacEncoderConfig = Global<import('./index').AacEncoderConfig>
type _AudioDataCopyToOptions = Global<import('./index').AudioDataCopyToOptions>
type _AudioDataInit = Global<import('./index').AudioDataInit>
type _AudioDecoderConfig = Global<import('./index').AudioDecoderConfig>
type _AudioDecoderSupport = Global<import('./index').AudioDecoderSupport>
type _AudioEncoderConfig = Global<import('./index').AudioEncoderConfig>
type _AudioEncoderSupport = Global<import('./index').AudioEncoderSupport>
type _AvcEncoderConfig = Global<import('./index').AvcEncoderConfig>
type _DOMRectInit = Global<import('./index').DOMRectInit>
type _EncodedAudioChunkInit = Global<import('./index').EncodedAudioChunkInit>
type _EncodedAudioChunkMetadata = Global<import('./index').EncodedAudioChunkMetadata>
type _EncodedVideoChunkInit = Global<import('./index').EncodedVideoChunkInit>
type _EncodedVideoChunkMetadata = Global<import('./index').EncodedVideoChunkMetadata>
type _ImageDecodeOptions = Global<import('./index').ImageDecodeOptions>
type _ImageDecodeResult = Global<import('./index').ImageDecodeResult>
type _ImageDecoderInit = Global<import('./index').ImageDecoderInit>
type _OpusEncoderConfig = Global<import('./index').OpusEncoderConfig>
type _PlaneLayout = Global<import('./index').PlaneLayout>
type _SvcOutputMetadata = Global<import('./index').SvcOutputMetadata>
type _VideoColorSpaceInit = Global<import('./index').VideoColorSpaceInit>
type _VideoDecoderConfig = Global<import('./index').VideoDecoderConfig>
type _VideoDecoderSupport = Global<import('./index').VideoDecoderSupport>
type _VideoEncoderConfig = Global<import('./index').VideoEncoderConfig>
type _VideoEncoderEncodeOptions = Global<import('./index').VideoEncoderEncodeOptions>
type _VideoEncoderEncodeOptionsForAvc = Global<import('./index').VideoEncoderEncodeOptionsForAvc>
type _VideoEncoderSupport = Global<import('./index').VideoEncoderSupport>
type _VideoFrameBufferInit = Global<import('./index').VideoFrameBufferInit>
type _VideoFrameCopyToOptions = Global<import('./index').VideoFrameCopyToOptions>
type _VideoFrameInit = Global<import('./index').VideoFrameInit>

type _AudioDecoderInit = Global<ConstructorParameters<WebCodecs['AudioDecoder']>[0]>
type _AudioEncoderInit = Global<ConstructorParameters<WebCodecs['AudioEncoder']>[0]>
type _VideoDecoderInit = Global<ConstructorParameters<WebCodecs['VideoDecoder']>[0]>
type _VideoEncoderInit = Global<ConstructorParameters<WebCodecs['VideoEncoder']>[0]>

declare global {
  interface VideoEncoder extends _VideoEncoder {}
  var VideoEncoder: typeof globalThis extends { onmessage: any; VideoEncoder: infer T } ? T : WebCodecs['VideoEncoder']

  interface VideoDecoder extends _VideoDecoder {}
  var VideoDecoder: typeof globalThis extends { onmessage: any; VideoDecoder: infer T } ? T : WebCodecs['VideoDecoder']

  interface AudioEncoder extends _AudioEncoder {}
  var AudioEncoder: typeof globalThis extends { onmessage: any; AudioEncoder: infer T } ? T : WebCodecs['AudioEncoder']

  interface AudioDecoder extends _AudioDecoder {}
  var AudioDecoder: typeof globalThis extends { onmessage: any; AudioDecoder: infer T } ? T : WebCodecs['AudioDecoder']

  interface VideoFrame extends _VideoFrame {}
  var VideoFrame: typeof globalThis extends { onmessage: any; VideoFrame: infer T } ? T : WebCodecs['VideoFrame']

  interface AudioData extends _AudioData {}
  var AudioData: typeof globalThis extends { onmessage: any; AudioData: infer T } ? T : WebCodecs['AudioData']

  interface EncodedVideoChunk extends _EncodedVideoChunk {}
  var EncodedVideoChunk: typeof globalThis extends { onmessage: any; EncodedVideoChunk: infer T }
    ? T
    : WebCodecs['EncodedVideoChunk']

  interface EncodedAudioChunk extends _EncodedAudioChunk {}
  var EncodedAudioChunk: typeof globalThis extends { onmessage: any; EncodedAudioChunk: infer T }
    ? T
    : WebCodecs['EncodedAudioChunk']

  interface ImageDecoder extends _ImageDecoder {}
  var ImageDecoder: typeof globalThis extends { onmessage: any; ImageDecoder: infer T } ? T : WebCodecs['ImageDecoder']

  interface VideoColorSpace extends _VideoColorSpace {}
  var VideoColorSpace: typeof globalThis extends { onmessage: any; VideoColorSpace: infer T }
    ? T
    : WebCodecs['VideoColorSpace']

  interface ImageTrack extends _ImageTrack {}
  var ImageTrack: typeof globalThis extends { onmessage: any; ImageTrack: infer T } ? T : WebCodecs['ImageTrack']

  interface ImageTrackList extends _ImageTrackList {}
  var ImageTrackList: typeof globalThis extends { onmessage: any; ImageTrackList: infer T }
    ? T
    : WebCodecs['ImageTrackList']

  interface DOMRectReadOnly extends _DOMRectReadOnly {}
  var DOMRectReadOnly: typeof globalThis extends { onmessage: any; DOMRectReadOnly: infer T }
    ? T
    : WebCodecs['DOMRectReadOnly']

  interface AacEncoderConfig extends _AacEncoderConfig {}
  interface AudioDataCopyToOptions extends _AudioDataCopyToOptions {}
  interface AudioDataInit extends _AudioDataInit {}
  interface AudioDecoderConfig extends _AudioDecoderConfig {}
  interface AudioDecoderInit extends _AudioDecoderInit {}
  interface AudioDecoderSupport extends _AudioDecoderSupport {}
  interface AudioEncoderConfig extends _AudioEncoderConfig {}
  interface AudioEncoderInit extends _AudioEncoderInit {}
  interface AudioEncoderSupport extends _AudioEncoderSupport {}
  interface AvcEncoderConfig extends _AvcEncoderConfig {}
  interface DOMRectInit extends _DOMRectInit {}
  interface EncodedAudioChunkInit extends _EncodedAudioChunkInit {}
  interface EncodedAudioChunkMetadata extends _EncodedAudioChunkMetadata {}
  interface EncodedVideoChunkInit extends _EncodedVideoChunkInit {}
  interface EncodedVideoChunkMetadata extends _EncodedVideoChunkMetadata {}
  interface ImageDecodeOptions extends _ImageDecodeOptions {}
  interface ImageDecodeResult extends _ImageDecodeResult {}
  interface ImageDecoderInit extends _ImageDecoderInit {}
  interface OpusEncoderConfig extends _OpusEncoderConfig {}
  interface PlaneLayout extends _PlaneLayout {}
  interface SvcOutputMetadata extends _SvcOutputMetadata {}
  interface VideoColorSpaceInit extends _VideoColorSpaceInit {}
  interface VideoDecoderConfig extends _VideoDecoderConfig {}
  interface VideoDecoderInit extends _VideoDecoderInit {}
  interface VideoDecoderSupport extends _VideoDecoderSupport {}
  interface VideoEncoderConfig extends _VideoEncoderConfig {}
  interface VideoEncoderEncodeOptions extends _VideoEncoderEncodeOptions {}
  interface VideoEncoderEncodeOptionsForAvc extends _VideoEncoderEncodeOptionsForAvc {}
  interface VideoEncoderInit extends _VideoEncoderInit {}
  interface VideoEncoderSupport extends _VideoEncoderSupport {}
  interface VideoFrameBufferInit extends _VideoFrameBufferInit {}
  interface VideoFrameCopyToOptions extends _VideoFrameCopyToOptions {}
  interface VideoFrameInit extends _VideoFrameInit {}
}

export {}
