// BrainBuilder client for ModelMistress chat, Misty, and Brainy workflows.
import { call } from '@/transport'

export interface LocalModelArtifact {
  name: string
  path: string
  format: string
  family: string
  size_mb: number
  loadable_gguf: boolean
}

export interface BrainBuilderStatus {
  brainbuilder_root?: string
  installed?: boolean
  saved_specs?: unknown[]
  experiments?: unknown[]
  [key: string]: unknown
}

export async function bbStatus(limit = 15): Promise<BrainBuilderStatus> {
  return call('brainbuilder.status', { limit })
}

export async function bbBrowseModels(filter = '', limit = 60): Promise<{ ok: boolean; count: number; scanned_roots: string[]; models: LocalModelArtifact[] }> {
  return call('brainbuilder.browse_models', { filter, limit })
}

export async function bbListComponents(): Promise<Record<string, unknown>> {
  return call('brainbuilder.list_components', {})
}

export async function bbPlanScale(backbone: string, params_b?: number): Promise<Record<string, unknown>> {
  const args: Record<string, unknown> = { backbone }
  if (params_b != null && params_b > 0) args.params_b = params_b
  return call('brainbuilder.plan_scale', args)
}

export async function bbDesignHybrid(goal: string, name?: string): Promise<Record<string, unknown>> {
  const args: Record<string, unknown> = { goal }
  if (name) args.name = name
  return call('brainbuilder.design_hybrid', args)
}

export async function bbDistill(params: {
  teacher: string
  student: string
  epochs?: number
  max_gpu_compute_pct?: number
  max_vram_pct?: number
  dataset_path?: string
  launch?: boolean
}): Promise<Record<string, unknown>> {
  return call('brainbuilder.distill', params)
}

export async function bbBenchmark(model?: string, suite = 'held_out_v2'): Promise<Record<string, unknown>> {
  const args: Record<string, unknown> = { suite }
  if (model) args.model = model
  return call('brainbuilder.benchmark', args)
}

export async function bbPromote(params: {
  model: string
  target_tier?: string
  honesty_report?: string
  notes?: string
}): Promise<Record<string, unknown>> {
  return call('brainbuilder.promote', params)
}

export async function routerAgents(): Promise<Record<string, unknown>> {
  return call('router.agents', {})
}

export async function routerExplain(input: string, has_image = false): Promise<Record<string, unknown>> {
  return call('router.explain', { input, has_image })
}

export async function routerSetRole(role: string, model: string): Promise<Record<string, unknown>> {
  return call('router.set_role', { role, model })
}
