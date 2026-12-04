// q5_decode: expand 5-bit grouped weights to int8.
//
// Original code written for this repository (Apache-2.0).  The layout below is defined by this example, not taken from
// any checkpoint; see docs/q5route-example.md for the format and for what adapting it to a real file involves.
//
// FORMAT Q5G16
//   A group is 16 weights that share one scale.  Three byte arrays hold the groups one after another:
//     lo[g * 8 + i / 2]   weight i's low four bits: the low nibble for even i, the high nibble for odd i
//     hi[g * 2 + i / 8]   weight i's fifth bit, at bit (i % 8) of that byte
//     sc[g]               the group's scale as float8 e4m3 (sign, 4 exponent bits with bias 7, 3 mantissa bits)
//   The 5-bit code is q = low | (fifth << 4).  It is offset binary: the weight is (q - 16) * scale, so q = 16 is zero.
//   The e4m3 pattern S.1111.111 (NaN in e4m3fn) is read as a scale of zero.
//
// OUTPUT
//   out[g * 16 + i] = clamp(rint((q - 16) * (scale * inv_out)), -127, 127) as int8.  inv_out must be finite.
//   rint is round-half-to-even, like numpy.rint, so a host reference can match every byte.

// A float8 e4m3 byte to float.  A normal number is rebuilt as a float32 bit pattern (exponent re-biased from 7 to 127,
// the three mantissa bits at the top of the 23); a subnormal is m * 2^-9.
__device__ __forceinline__ float e4m3_scale(unsigned int b) {
  const unsigned int exp = (b >> 3) & 15u;
  const unsigned int man = b & 7u;
  if (exp == 15u && man == 7u) return 0.0f;
  float mag;
  if (exp == 0u) {
    mag = (float)man * 0.001953125f;  // 2^-9
  } else {
    mag = __uint_as_float(((exp + 120u) << 23) | (man << 20));
  }
  return (b & 0x80u) ? -mag : mag;
}

extern "C" __global__ void q5_decode_int8(const unsigned char* __restrict__ lo, const unsigned char* __restrict__ hi,
                                          const unsigned char* __restrict__ sc, signed char* __restrict__ out,
                                          float inv_out, int n_groups) {
  const int g = blockIdx.x * blockDim.x + threadIdx.x;
  if (g >= n_groups) return;

  const float s = e4m3_scale(sc[g]) * inv_out;
  const unsigned char* low_bytes = lo + (size_t)g * 8;
  const unsigned int fifth_bits = (unsigned int)hi[(size_t)g * 2] | ((unsigned int)hi[(size_t)g * 2 + 1] << 8);
  signed char* dst = out + (size_t)g * 16;

#pragma unroll
  for (int i = 0; i < 16; ++i) {
    const unsigned int four = ((unsigned int)low_bytes[i >> 1] >> ((i & 1) * 4)) & 15u;
    const unsigned int q = four | (((fifth_bits >> i) & 1u) << 4);
    float v = rintf((float)((int)q - 16) * s);
    v = fminf(fmaxf(v, -127.0f), 127.0f);
    dst[i] = (signed char)(int)v;
  }
}
