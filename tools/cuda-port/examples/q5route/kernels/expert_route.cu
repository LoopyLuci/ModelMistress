// expert_route: the routing step of a mixture-of-experts layer, for one token.
//
// Original code written for this repository (Apache-2.0).  The method is the "sigmoid gate with a selection bias" one:
// every expert gets gate = sigmoid(logit); the experts are CHOSEN by gate + bias[e] (the bias only steers the choice);
// the mixing weights of the chosen experts come from the plain gates, normalised to sum to `scale`.
//
// Two kernels, launched one after the other:
//   router_logits   grid = n_experts blocks of 32 threads.  Block e computes logits[e] = dot(w[e, :], x) with each lane
//                   walking the row in strides of 32 and the lanes meeting in a shuffle tree.
//   router_select   one block of ROUTE_THREADS (256) threads.  Experts >= n_experts are padding and never chosen.
//                   Picks k experts by repeated block-wide arg-max over the choice scores; equal scores go to the lower
//                   expert number, so the result does not depend on thread timing.  Fewer than k real experts leave
//                   ids = -1 and weight = 0 in the empty slots.

#ifndef MAX_EXPERTS
#define MAX_EXPERTS 512
#endif
#define ROUTE_THREADS 256
#define NONE_SCORE (-3.0e38f)

extern "C" __global__ void router_logits(const float* __restrict__ x, const float* __restrict__ w,
                                         float* __restrict__ logits, int dim, int n_experts) {
  const int e = blockIdx.x;
  if (e >= n_experts) return;
  const float* row = w + (size_t)e * dim;
  float acc = 0.0f;
  for (int j = threadIdx.x; j < dim; j += 32) acc += row[j] * x[j];
  for (int off = 16; off > 0; off >>= 1) acc += __shfl_xor_sync(0xffffffffu, acc, off, 32);
  if (threadIdx.x == 0) logits[e] = acc;
}

extern "C" __global__ void router_select(const float* __restrict__ logits, const float* __restrict__ bias,
                                         int* __restrict__ ids, float* __restrict__ weights, int n_experts, int k,
                                         float scale) {
  __shared__ float gate[MAX_EXPERTS];
  __shared__ float choice[MAX_EXPERTS];
  __shared__ float best_val[ROUTE_THREADS];
  __shared__ int best_idx[ROUTE_THREADS];
  __shared__ int picked[16];

  const int t = threadIdx.x;
  for (int e = t; e < n_experts; e += ROUTE_THREADS) {
    const float g = 1.0f / (1.0f + expf(-logits[e]));
    gate[e] = g;
    choice[e] = g + bias[e];
  }
  __syncthreads();

  for (int round = 0; round < k; ++round) {
    float v = NONE_SCORE;
    int idx = -1;
    for (int e = t; e < n_experts; e += ROUTE_THREADS) {
      if (choice[e] > v) {  // strict: the first (lowest) e wins a tie inside one thread, which walks upwards
        v = choice[e];
        idx = e;
      }
    }
    best_val[t] = v;
    best_idx[t] = idx;
    __syncthreads();
    for (int stride = ROUTE_THREADS / 2; stride > 0; stride >>= 1) {
      if (t < stride) {
        const float ov = best_val[t + stride];
        const int oi = best_idx[t + stride];
        const bool other_wins = (oi >= 0) && (best_idx[t] < 0 || ov > best_val[t] || (ov == best_val[t] && oi < best_idx[t]));
        if (other_wins) {
          best_val[t] = ov;
          best_idx[t] = oi;
        }
      }
      __syncthreads();
    }
    if (t == 0) {
      const int win = best_idx[0];
      picked[round] = win;
      if (win >= 0) choice[win] = NONE_SCORE;  // taken: no later round can pick it again
    }
    __syncthreads();
  }

  if (t == 0) {
    float total = 0.0f;
    for (int r = 0; r < k; ++r) {
      if (picked[r] >= 0) total += gate[picked[r]];
    }
    for (int r = 0; r < k; ++r) {
      ids[r] = picked[r];
      weights[r] = picked[r] >= 0 ? gate[picked[r]] / total * scale : 0.0f;
    }
  }
}
