//! Wrapping byte sum with exact tails and unaligned loads.
pub fn portable(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |n, &b| n.wrapping_add(b as u64))
}
#[cfg(all(not(rum_safe), target_arch = "aarch64"))]
#[target_feature(enable = "neon")]
unsafe fn neon(bytes: &[u8]) -> u64 {
    use ::std::arch::aarch64::*;
    // Accumulate 4 independent uint16x8_t streams over 32x64B = 2048B blocks.
    // Each u16 lane adds <= 32 * (255 + 255) = 16,320, so the sum of all 4
    // streams is <= 65,280 <= u16::MAX (zero overflow), then widens to u64.
    let mut acc64 = vdupq_n_u64(0);
    let mut blocks = bytes.chunks_exact(2048);
    for block in &mut blocks {
        let mut a0 = vdupq_n_u16(0);
        let mut a1 = vdupq_n_u16(0);
        let mut a2 = vdupq_n_u16(0);
        let mut a3 = vdupq_n_u16(0);
        let mut ptr = block.as_ptr();
        for _ in 0..32 {
            // SAFETY: block has 2048 initialized bytes (32 * 64); LD1 accepts unaligned loads.
            unsafe {
                a0 = vpadalq_u8(a0, vld1q_u8(ptr));
                a1 = vpadalq_u8(a1, vld1q_u8(ptr.add(16)));
                a2 = vpadalq_u8(a2, vld1q_u8(ptr.add(32)));
                a3 = vpadalq_u8(a3, vld1q_u8(ptr.add(48)));
                ptr = ptr.add(64);
            }
        }
        let sum16 = vaddq_u16(vaddq_u16(a0, a1), vaddq_u16(a2, a3));
        acc64 = vpadalq_u32(acc64, vpaddlq_u16(sum16));
    }
    let mut tail16 = blocks.remainder().chunks_exact(16);
    let mut rem_acc16 = vdupq_n_u16(0);
    for chunk in &mut tail16 {
        // SAFETY: chunks_exact yields 16 initialized bytes; <= 127 iterations so <= 64,770 <= u16::MAX.
        rem_acc16 = vpadalq_u8(rem_acc16, unsafe { vld1q_u8(chunk.as_ptr()) });
    }
    acc64 = vpadalq_u32(acc64, vpaddlq_u16(rem_acc16));
    let n = vaddvq_u64(acc64);
    n.wrapping_add(portable(tail16.remainder()))
}
#[cfg(all(not(rum_safe), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn avx2(bytes: &[u8]) -> u64 {
    use ::std::arch::x86_64::*;
    let mut it = bytes.chunks_exact(32);
    let mut sums = _mm256_setzero_si256();
    for chunk in &mut it {
        // SAFETY: full 32-byte chunk with no alignment requirement.
        let x = unsafe { _mm256_loadu_si256(chunk.as_ptr().cast()) };
        sums = _mm256_add_epi64(sums, _mm256_sad_epu8(x, _mm256_setzero_si256()));
    }
    let mut lanes = [0u64; 4];
    // SAFETY: four u64 lanes fill the 256-bit register.
    unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), sums) };
    lanes
        .into_iter()
        .fold(portable(it.remainder()), u64::wrapping_add)
}
pub fn checksum(bytes: &[u8]) -> u64 {
    #[cfg(all(not(rum_safe), target_arch = "aarch64"))]
    if ::std::arch::is_aarch64_feature_detected!("neon") {
        return unsafe { neon(bytes) };
    }
    #[cfg(all(not(rum_safe), target_arch = "x86_64"))]
    if ::std::is_x86_feature_detected!("avx2") {
        return unsafe { avx2(bytes) };
    }
    portable(bytes)
}
