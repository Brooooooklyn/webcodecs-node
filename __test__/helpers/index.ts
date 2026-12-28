/**
 * Test helpers index
 *
 * Re-exports all test utilities for convenient importing.
 */

import { getPreferredHardwareAccelerator, VideoEncoder } from '../../index.js'

/**
 * Check if we're running in a CI environment.
 */
function isCI(): boolean {
  return Boolean(process.env.CI || process.env.GITHUB_ACTIONS)
}

/**
 * Check if hardware acceleration is available and usable on this system.
 * Returns true only if there's a working hardware accelerator AND we're not in CI.
 *
 * Note: In CI environments (GitHub Actions, etc.), hardware accelerators like VideoToolbox
 * may be detected as "available" but are not actually usable because of VM limitations.
 */
export function hasHardwareAcceleration(): boolean {
  // In CI environments, hardware is detected but not usable
  if (isCI()) {
    return false
  }
  return getPreferredHardwareAccelerator() !== null
}

/**
 * Check if HEVC alpha encoding is supported (requires libx265 built with -DENABLE_ALPHA=ON).
 */
export async function hasHevcAlphaSupport(): Promise<boolean> {
  const { supported } = await VideoEncoder.isConfigSupported({
    codec: 'hev1.1.6.L93.B0',
    width: 64,
    height: 64,
    alpha: 'keep',
    hardwareAcceleration: 'prefer-software',
  })
  return supported === true
}

export * from './frame-generator.js'
export * from './frame-comparator.js'
export * from './codec-matrix.js'
export * from './audio-generator.js'
export * from './wpt-utils.js'

export type { EncodedAudioChunk, EncodedAudioChunkMetadata, EncodedVideoChunk } from '../../index.js'
