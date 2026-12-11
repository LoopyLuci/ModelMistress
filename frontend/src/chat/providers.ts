// Cloud providers and what the model pickers show (provider.*).
import { call } from '@/transport'

export interface CloudModel { id: string; name: string; shown: boolean }
export interface CloudProvider {
  id: string
  name: string
  base_url: string
  kind: string
  has_key: boolean
  shown: boolean
  models: CloudModel[]
}
export interface Providers {
  providers: CloudProvider[]
  local: { id: string; name: string; shown: boolean }[]
  presets: { id: string; name: string; base_url: string; kind: string }[]
  hidden_models: string[]
}

export const providerCall = async (op: string, args: Record<string, unknown> = {}): Promise<Providers> =>
  (await call(op, args)) as Providers
