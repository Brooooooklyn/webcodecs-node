/**
 * Frame comparison utilities
 *
 * Provides PSNR (Peak Signal-to-Noise Ratio) calculation for
 * comparing original and decoded video frames in lossy codec tests.
 */

/**
 * PSNR quality thresholds
 *
 * These thresholds are based on typical video codec quality metrics:
 * - 30 dB: Acceptable quality for lossy compression
 * - 35 dB: Good quality
 * - 40 dB: High quality, hard to distinguish from original
 * - 50 dB+: Near-lossless
 */
export const PSNRThresholds = {
  /** Minimum acceptable quality for lossy codecs */
  acceptable: 30,
  /** Good quality threshold */
  good: 35,
  /** High quality, nearly indistinguishable from original */
  high: 40,
  /** Near-lossless quality */
  nearLossless: 50,
} as const

/**
 * Calculate Mean Squared Error between two buffers
 *
 * MSE = (1/n) * sum((original[i] - decoded[i])^2)
 */
function calculateMSE(original: Uint8Array, decoded: Uint8Array): number {
  if (original.length !== decoded.length) {
    throw new Error(`Buffer size mismatch: original=${original.length}, decoded=${decoded.length}`)
  }

  if (original.length === 0) {
    return 0
  }

  let sumSquaredError = 0
  for (let i = 0; i < original.length; i++) {
    const diff = original[i] - decoded[i]
    sumSquaredError += diff * diff
  }

  return sumSquaredError / original.length
}

/**
 * Compare raw buffers and return quality metrics
 */
export function compareBuffers(original: Uint8Array, decoded: Uint8Array): { psnr: number; acceptable: boolean } {
  const mse = calculateMSE(original, decoded)
  const psnr = mse === 0 ? Infinity : 10 * Math.log10((255 * 255) / mse)
  return { psnr, acceptable: psnr >= PSNRThresholds.acceptable }
}

/**
 * Format PSNR value for display
 */
export function formatPSNR(psnr: number): string {
  if (psnr === Infinity) {
    return 'Inf dB (identical)'
  }
  return `${psnr.toFixed(2)} dB`
}

/**
 * Get quality description based on PSNR value
 */
export function getQualityDescription(psnr: number): string {
  if (psnr === Infinity) return 'identical'
  if (psnr >= PSNRThresholds.nearLossless) return 'near-lossless'
  if (psnr >= PSNRThresholds.high) return 'high'
  if (psnr >= PSNRThresholds.good) return 'good'
  if (psnr >= PSNRThresholds.acceptable) return 'acceptable'
  return 'poor'
}
