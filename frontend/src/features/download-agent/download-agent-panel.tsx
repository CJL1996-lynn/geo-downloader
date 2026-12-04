import { useEffect, useRef, useState } from 'react'
import { ArrowUp, FolderOpen, MessagesSquare, RotateCcw, Settings2, X } from 'lucide-react'
import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

function useZh() {
  const { t } = useTranslation()
  return (key: string, options?: Record<string, unknown>) => t(key, { ...options, lng: 'zh-CN' })
}

import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { getSettings, saveSettings } from '@/features/settings/settings-api'
import { isTauriRuntime } from '@/lib/tauri'
import { cn } from '@/lib/utils'
import {
  downloadAgentChat,
  downloadAgentConfirm,
  downloadAgentDeleteApiKey,
  downloadAgentExportSheets,
  downloadAgentProbe,
  downloadAgentReset,
  downloadAgentSetApiKey,
  downloadAgentStatus,
  type AgentReply,
  type PlanCard,
} from './download-agent-api'

const OPEN_KEY = 'geod.downloadAgent.open'

interface ChatMessage {
  id: string
  role: 'user' | 'assistant'
  text: string
  plan?: PlanCard | null
  phase?: string
  modelNote?: string | null
}

function sessionStorageId() {
  const existing = sessionStorage.getItem('geod.downloadAgent.session')
  if (existing) return existing
  const created = crypto.randomUUID()
  sessionStorage.setItem('geod.downloadAgent.session', created)
  return created
}

export function readDownloadAgentOpen() {
  return localStorage.getItem(OPEN_KEY) !== '0'
}

export function DownloadAgentButton({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  const t = useZh()
  return (
    <Button
      type="button"
      size="icon"
      variant="ghost"
      aria-label={open ? t('downloadAgent.close') : t('downloadAgent.open')}
      aria-pressed={open}
      title={t('downloadAgent.open')}
      className={cn(open && 'bg-primary/10 text-primary hover:bg-primary/15 hover:text-primary')}
      onClick={onToggle}
    >
      <MessagesSquare className="size-4" />
    </Button>
  )
}

export function DownloadAgentPanel({ open, onClose }: { open: boolean; onClose: () => void }) {
  const t = useZh()
  const [sessionId, setSessionId] = useState(sessionStorageId)
  const [messages, setMessages] = useState<ChatMessage[]>([])
  const [draft, setDraft] = useState('')
  const [pending, setPending] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [baseUrl, setBaseUrl] = useState('http://127.0.0.1:11434/v1')
  const [model, setModel] = useState('qwen2.5:7b')
  const [apiKey, setApiKey] = useState('')
  const [keyConfigured, setKeyConfigured] = useState(false)
  const scroller = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!isTauriRuntime()) return
    void downloadAgentStatus().then((status) => {
      setBaseUrl(status.baseUrl || 'http://127.0.0.1:11434/v1')
      setModel(status.model || 'qwen2.5:7b')
      setKeyConfigured(status.apiKeyConfigured)
    }).catch(() => undefined)
  }, [])

  useEffect(() => {
    scroller.current?.scrollTo({ top: scroller.current.scrollHeight })
  }, [messages, pending, open])

  function pushReply(reply: AgentReply) {
    setMessages((current) => [
      ...current,
      {
        id: crypto.randomUUID(),
        role: 'assistant',
        text: reply.reply,
        plan: reply.plan,
        phase: reply.phase,
        modelNote: reply.modelNote,
      },
    ])
  }

  async function send(text: string) {
    const trimmed = text.trim()
    if (!trimmed || pending) return
    if (!isTauriRuntime()) {
      toast.error(t('downloadAgent.desktopOnly'))
      return
    }
    setDraft('')
    setMessages((current) => [...current, { id: crypto.randomUUID(), role: 'user', text: trimmed }])
    setPending(true)
    try {
      pushReply(await downloadAgentChat(sessionId, trimmed))
    } catch (error) {
      toast.error(t('downloadAgent.error', { message: error instanceof Error ? error.message : String(error) }))
    } finally {
      setPending(false)
    }
  }

  async function confirm() {
    if (pending || !isTauriRuntime()) return
    setMessages((current) => [...current, { id: crypto.randomUUID(), role: 'user', text: t('downloadAgent.confirm') }])
    setPending(true)
    try {
      pushReply(await downloadAgentConfirm(sessionId))
    } catch (error) {
      toast.error(t('downloadAgent.error', { message: error instanceof Error ? error.message : String(error) }))
    } finally {
      setPending(false)
    }
  }

  async function chooseFolder() {
    if (!isTauriRuntime()) {
      toast.error(t('downloadAgent.desktopOnly'))
      return
    }
    const picked = await openDialog({ directory: true, title: t('downloadAgent.chooseFolder') })
    if (typeof picked === 'string') void send(`保存到 ${picked}`)
  }

  async function exportSheets(plan: PlanCard) {
    if (!isTauriRuntime()) return
    const path = await saveDialog({
      defaultPath: `gbt13989-${plan.adcode}.geojson`,
      filters: [{ name: 'GeoJSON', extensions: ['geojson'] }, { name: 'CSV', extensions: ['csv'] }],
    })
    if (typeof path !== 'string') return
    try {
      await downloadAgentExportSheets(sessionId, path)
      toast.success(path)
    } catch (error) {
      toast.error(t('downloadAgent.error', { message: error instanceof Error ? error.message : String(error) }))
    }
  }

  async function saveModel() {
    if (!isTauriRuntime()) {
      toast.error(t('downloadAgent.desktopOnly'))
      return
    }
    const current = await getSettings()
    await saveSettings({
      ...current,
      download_agent_base_url: baseUrl.trim() || 'http://127.0.0.1:11434/v1',
      download_agent_model: model.trim() || 'qwen2.5:7b',
    })
    if (apiKey.trim()) {
      await downloadAgentSetApiKey(apiKey.trim())
      setKeyConfigured(true)
      setApiKey('')
    }
    toast.success(t('downloadAgent.modelSaved'))
  }

  async function probeModel() {
    try {
      toast.success(await downloadAgentProbe())
    } catch (error) {
      toast.error(t('downloadAgent.error', { message: error instanceof Error ? error.message : String(error) }))
    }
  }

  async function resetChat() {
    if (isTauriRuntime()) await downloadAgentReset(sessionId).catch(() => undefined)
    const created = crypto.randomUUID()
    sessionStorage.setItem('geod.downloadAgent.session', created)
    setSessionId(created)
    setMessages([])
    setDraft('')
  }

  return (
    <aside
      className={cn('h-full w-[380px] shrink-0 flex-col border-l bg-background', open ? 'flex' : 'hidden')}
      aria-label={t('downloadAgent.title')}
    >
      <div className="flex h-12 shrink-0 items-center gap-2 border-b px-3">
        <MessagesSquare className="size-4 text-primary" />
        <div className="min-w-0 flex-1">
          <div className="text-sm font-semibold leading-none">{t('downloadAgent.title')}</div>
          <div className="mt-1 truncate text-[11px] text-muted-foreground">{t('downloadAgent.subtitle')}</div>
        </div>
        <Button type="button" size="icon" variant="ghost" className="size-8" title={t('downloadAgent.model')} onClick={() => setSettingsOpen((value) => !value)}>
          <Settings2 className="size-4" />
        </Button>
        <Button type="button" size="icon" variant="ghost" className="size-8" title={t('downloadAgent.reset')} onClick={() => void resetChat()}>
          <RotateCcw className="size-4" />
        </Button>
        <Button type="button" size="icon" variant="ghost" className="size-8" aria-label={t('downloadAgent.close')} onClick={onClose}>
          <X className="size-4" />
        </Button>
      </div>
      {settingsOpen && (
        <div className="shrink-0 space-y-2 border-b bg-muted/30 p-3 text-xs">
          <div className="space-y-1">
            <Label htmlFor="download-agent-url">{t('downloadAgent.modelUrl')}</Label>
            <Input id="download-agent-url" value={baseUrl} onChange={(event) => setBaseUrl(event.target.value)} spellCheck={false} />
          </div>
          <div className="space-y-1">
            <Label htmlFor="download-agent-model">{t('downloadAgent.modelName')}</Label>
            <Input id="download-agent-model" value={model} onChange={(event) => setModel(event.target.value)} spellCheck={false} />
          </div>
          <div className="space-y-1">
            <Label htmlFor="download-agent-key">{t('downloadAgent.modelKey')}</Label>
            <Input id="download-agent-key" type="password" value={apiKey} placeholder={keyConfigured ? '••••••' : ''} onChange={(event) => setApiKey(event.target.value)} spellCheck={false} />
          </div>
          <p className="leading-5 text-muted-foreground">{t('downloadAgent.modelHelp')}</p>
          <div className="flex flex-wrap gap-2">
            <Button type="button" size="sm" onClick={() => void saveModel()}>{t('downloadAgent.modelSave')}</Button>
            <Button type="button" size="sm" variant="outline" onClick={() => void probeModel()}>{t('downloadAgent.modelProbe')}</Button>
            {keyConfigured && (
              <Button type="button" size="sm" variant="ghost" onClick={() => void downloadAgentDeleteApiKey().then(() => setKeyConfigured(false))}>
                {t('settings.ai.removeKey')}
              </Button>
            )}
          </div>
        </div>
      )}
      <div ref={scroller} className="min-h-0 flex-1 overflow-y-auto px-3 py-4">
        {messages.length === 0 ? (
          <EmptyState onExample={(example) => void send(example)} />
        ) : (
          <div className="space-y-3">
            {messages.map((message, index) => (
              <div key={message.id} className={cn('flex', message.role === 'user' ? 'justify-end' : 'justify-start')}>
                <div className={cn('max-w-[95%] space-y-2', message.role === 'user' && 'max-w-[85%]')}>
                  <div className={cn(
                    'whitespace-pre-wrap rounded-2xl px-3 py-2 text-sm leading-6',
                    message.role === 'user' ? 'bg-primary text-primary-foreground' : 'bg-muted text-foreground',
                  )}>
                    {message.text}
                  </div>
                  {message.modelNote && <p className="px-1 text-[11px] leading-5 text-muted-foreground">{message.modelNote}</p>}
                  {message.plan && (
                    <PlanView
                      plan={message.plan}
                      canConfirm={message.phase === 'awaiting_confirm' && index === messages.length - 1 && !pending}
                      onConfirm={() => void confirm()}
                      onExport={() => void exportSheets(message.plan!)}
                    />
                  )}
                </div>
              </div>
            ))}
            {pending && <p className="text-xs text-muted-foreground">{t('downloadAgent.thinking')}</p>}
          </div>
        )}
      </div>
      <form
        className="shrink-0 border-t p-3"
        onSubmit={(event) => {
          event.preventDefault()
          void send(draft)
        }}
      >
        <div className="rounded-xl border bg-background shadow-sm">
          <textarea
            value={draft}
            rows={2}
            placeholder={t('downloadAgent.placeholder')}
            className="max-h-36 w-full resize-none bg-transparent px-3 pt-3 text-sm outline-none placeholder:text-muted-foreground"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.shiftKey) {
                event.preventDefault()
                void send(draft)
              }
            }}
          />
          <div className="flex items-center justify-between px-2 pb-2">
            <Button type="button" size="icon" variant="ghost" className="size-8" title={t('downloadAgent.chooseFolder')} onClick={() => void chooseFolder()}>
              <FolderOpen className="size-4" />
            </Button>
            <Button type="submit" size="icon" className="size-8 rounded-full" disabled={pending || !draft.trim()} aria-label={t('downloadAgent.send')}>
              <ArrowUp className="size-4" />
            </Button>
          </div>
        </div>
        <p className="mt-1.5 text-[11px] text-muted-foreground">{t('downloadAgent.inputHint')}</p>
      </form>
    </aside>
  )
}

function EmptyState({ onExample }: { onExample: (text: string) => void }) {
  const t = useZh()
  return (
    <div className="flex h-full min-h-[280px] flex-col items-center justify-center px-4 text-center">
      <div className="mb-4 flex size-16 items-center justify-center rounded-full bg-primary/10 text-primary">
        <svg viewBox="0 0 64 64" className="size-9" aria-hidden="true">
          <rect x="8" y="14" width="30" height="24" rx="4" fill="none" stroke="currentColor" strokeWidth="2" />
          <path d="M14 30l6-6 5 4 6-8 5 6" fill="none" stroke="currentColor" strokeWidth="2" />
          <circle cx="44" cy="40" r="12" fill="currentColor" opacity="0.15" />
          <path d="M39 40h10M44 35v10" stroke="currentColor" strokeWidth="2" />
        </svg>
      </div>
      <h2 className="text-base font-semibold">{t('downloadAgent.emptyTitle')}</h2>
      <p className="mt-2 max-w-[280px] text-sm leading-6 text-muted-foreground">{t('downloadAgent.emptyBody')}</p>
      <button
        type="button"
        className="mt-4 rounded-full border px-3 py-1.5 text-xs text-foreground hover:bg-muted"
        onClick={() => onExample(t('downloadAgent.example'))}
      >
        {t('downloadAgent.example')}
      </button>
    </div>
  )
}

function PlanView({ plan, canConfirm, onConfirm, onExport }: { plan: PlanCard; canConfirm: boolean; onConfirm: () => void; onExport: () => void }) {
  const t = useZh()
  const layout = plan.layout === 'sheets'
    ? t('downloadAgent.layoutSheets', { count: plan.sheetCount })
    : t('downloadAgent.layoutSingle')
  const clip = plan.clip === 'full_frame' ? t('downloadAgent.clipFull') : t('downloadAgent.clipIntersection')
  return (
    <div className="space-y-2 rounded-xl border bg-background p-3 text-xs leading-5">
      <div className="flex items-center justify-between gap-2">
        <div className="font-semibold">{t('downloadAgent.planTitle')}</div>
        <div className="text-muted-foreground">{t('downloadAgent.notStarted')}</div>
      </div>
      <Row label={t('downloadAgent.place')} value={`${plan.placeName} · ${plan.adcode}`} />
      <p className="text-muted-foreground">{plan.boundaryNote}</p>
      <Row label={t('downloadAgent.source')} value={`${plan.sourceName} (${plan.sourceId})`} />
      <Row label={t('downloadAgent.layout')} value={layout} />
      <Row label={t('downloadAgent.clip')} value={clip} />
      <Row label={t('downloadAgent.zoom')} value={plan.zooms.map((zoom) => `z${zoom}`).join(', ')} />
      <Row label={t('downloadAgent.format')} value={`${plan.format} · ${plan.compression.toUpperCase()} · ${plan.buildPyramid ? t('downloadAgent.pyramidOn') : t('downloadAgent.pyramidOff')}`} />
      <p className="text-muted-foreground">{plan.pyramidNote}</p>
      <Row label={t('downloadAgent.overlays')} value={plan.overlays.length ? plan.overlays.join(', ') : t('downloadAgent.overlaysNone')} />
      <Row label={t('downloadAgent.concurrency')} value={t('downloadAgent.concurrencyValue', { count: plan.concurrency, batch: plan.batchLimit })} />
      <Row label={t('downloadAgent.naming')} value={plan.namingExample} />
      <Row label={t('downloadAgent.saveDir')} value={plan.saveDir} />
      <p><span className="text-muted-foreground">{t('downloadAgent.proxy')}：</span>{plan.proxyLabel}</p>
      <p><span className="text-muted-foreground">{t('downloadAgent.missing')}：</span>{plan.missingTileLabel}</p>
      <p className="text-muted-foreground">{plan.loginNote}</p>
      <p className="text-muted-foreground">{plan.legalNote}</p>
      {plan.sheetNumbers.length > 0 && (
        <div>
          <div className="mb-1 text-muted-foreground">{t('downloadAgent.sheets')}（{plan.sheetCount}）</div>
          <div className="max-h-28 overflow-y-auto rounded-md bg-muted/50 p-2 font-mono text-[11px] leading-5">
            {plan.sheetNumbers.join('、')}
          </div>
        </div>
      )}
      <p>
        {t('downloadAgent.estimateValue', {
          tiles: plan.tileCount.toLocaleString(),
          download: plan.tileDownloadMb.toFixed(1),
          output: plan.estimatedOutputMb.toFixed(1),
        })}
      </p>
      <p className="text-muted-foreground">{plan.estimateNote}</p>
      {plan.warnings.length > 0 && <p>{t('downloadAgent.warnings')}：{plan.warnings.join('；')}</p>}
      <div className="flex flex-wrap gap-2 pt-1">
        <Button type="button" size="sm" disabled={!canConfirm} onClick={onConfirm}>{t('downloadAgent.confirm')}</Button>
        <Button type="button" size="sm" variant="outline" onClick={onExport}>{t('downloadAgent.exportSheets')}</Button>
      </div>
    </div>
  )
}

function Row({ label, value }: { label: string; value: string }) {
  return (
    <p>
      <span className="text-muted-foreground">{label}：</span>
      <span className="break-all">{value}</span>
    </p>
  )
}
