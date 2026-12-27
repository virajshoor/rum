//! Wrapping byte sum with exact tails and unaligned loads.
pub fn portable(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |n, &b| n.wrapping_add(b as u64))
}
#[cfg(all(not(rum_safe), target_arch = "aarch64"))]
#[target_feature(enable = "neon")]
unsafe fn neon(bytes: &[u8]) -> u64 {
    use ::std::arch::aarch64::*;
    let mut it = bytes.chunks_exact(16);
    let mut n = 0u64;
    for chunk in &mut it {
        // SAFETY: chunks_exact yields 16 initialized bytes. LD1 accepts unaligned data.
        n = n.wrapping_add(vaddlvq_u8(unsafe { vld1q_u8(chunk.as_ptr()) }) as u64);
    }
    n.wrapping_add(portable(it.remainder()))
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
