// ReferenceEngine client for ModelMistress: token-efficient local & web retrieval.
import { call } from '@/transport'

export interface RefHit {
  index: number
  title: string
  source: string
  source_type: string
  url_or_path: string
  score: number
  snippet: string
  citation: string
}

export interface CompressionStats {
  raw_tokens: number
  compressed_tokens: number
  tokens_saved: number
  savings_pct: number
  budget_tokens: number
  deduped_count: number
}

export interface RefHealth {
  ok: boolean
  reachable: boolean
  base_url: string
  health?: Record<string, unknown>
  stats?: Record<string, unknown> | null
  error?: string
  hint?: string
}

export interface RefSearchResult {
  ok: boolean
  reachable: boolean
  cached?: boolean
  base_url: string
  query: string
  mode?: string
  source_type?: string
  total_raw?: number
  hits: RefHit[]
  compression?: CompressionStats
  context_block: string
  error?: string
  hint?: string
}

export interface RefSource {
  id?: string
  name?: string
  type?: string
  path?: string
  url?: string
  status?: string
  documentCount?: number
  [key: string]: unknown
}

export async function refHealth(baseUrl?: string): Promise<RefHealth> {
  return call('refengine.health', baseUrl ? { base_url: baseUrl } : {})
}

export async function refSearch(params: {
  query: string
  limit?: number
  mode?: 'hybrid' | 'fulltext'
  source_type?: string
  max_tokens?: number
  use_cache?: boolean
  base_url?: string
}): Promise<RefSearchResult> {
  return call('refengine.search', params)
}

export async function refContext(params: {
  query: string
  limit?: number
  mode?: 'hybrid' | 'fulltext'
  max_tokens?: number
  base_url?: string
}): Promise<RefSearchResult> {
  return call('refengine.context', params)
}

export async function refSources(baseUrl?: string): Promise<{ ok: boolean; reachable: boolean; base_url: string; sources: RefSource[]; error?: string }> {
  return call('refengine.sources', baseUrl ? { base_url: baseUrl } : {})
}

export async function refTriggerIndex(sourceId?: string, baseUrl?: string): Promise<Record<string, unknown>> {
  const args: Record<string, unknown> = {}
  if (sourceId) args.source_id = sourceId
  if (baseUrl) args.base_url = baseUrl
  return call('refengine.index_trigger', args)
}
