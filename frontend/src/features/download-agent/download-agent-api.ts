import { invokeCommand } from '@/lib/tauri'

export interface PlanCard {
  placeName: string
  adcode: string
  boundaryNote: string
  sourceId: string
  sourceName: string
  layout: 'sheets' | 'single' | string
  clip: 'full_frame' | 'intersection' | string
  zooms: number[]
  format: string
  compression: string
  buildPyramid: boolean
  pyramidNote: string
  overlays: string[]
  concurrency: number
  batchLimit: number
  namingExample: string
  saveDir: string
  proxyLabel: string
  missingTileLabel: string
  loginNote: string
  legalNote: string
  sheetCount: number
  sheetNumbers: string[]
  tileCount: number
  tileDownloadMb: number
  estimatedOutputMb: number
  estimateNote: string
  warnings: string[]
}

export interface AgentReply {
  reply: string
  phase: 'collecting' | 'awaiting_confirm' | 'started' | string
  plan?: PlanCard | null
  modelNote?: string | null
  startedTaskIds: string[]
}

export interface AgentStatus {
  baseUrl: string
  model: string
  apiKeyConfigured: boolean
}

export function downloadAgentChat(sessionId: string, message: string) {
  return invokeCommand<AgentReply>('download_agent_chat', { sessionId, message })
}

export function downloadAgentConfirm(sessionId: string) {
  return invokeCommand<AgentReply>('download_agent_confirm', { sessionId })
}

export function downloadAgentReset(sessionId: string) {
  return invokeCommand<void>('download_agent_reset', { sessionId })
}

export function downloadAgentExportSheets(sessionId: string, path: string) {
  return invokeCommand<string>('download_agent_export_sheets', { sessionId, path })
}

export function downloadAgentStatus() {
  return invokeCommand<AgentStatus>('download_agent_status')
}

export function downloadAgentProbe() {
  return invokeCommand<string>('download_agent_probe')
}

export function downloadAgentSetApiKey(apiKey: string) {
  return invokeCommand<void>('download_agent_set_api_key', { apiKey })
}

export function downloadAgentDeleteApiKey() {
  return invokeCommand<void>('download_agent_delete_api_key')
}
