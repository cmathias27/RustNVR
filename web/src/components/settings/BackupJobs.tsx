import { AlertTriangle, CheckCircle2, CircleDashed, FolderOpen, KeyRound, Pencil, Play, Plus, RotateCcw, Save, ScanSearch, ShieldCheck, Trash2, Wifi } from 'lucide-react'
import { useEffect, useState } from 'react'
import { describeError } from '../../api/client'
import { confirmBackupDeletes, deleteBackupJob, getBackups, getRclone, runBackupJob, setBackupSettings, testBackupJob, verifyBackupJob } from '../../api/endpoints'
import { useLive } from '../../data/DataContext'
import { useAsync } from '../../hooks/useAsync'
import { formatBytes, formatDateTime } from '../../lib/format'
import { t } from '../../lib/i18n'
import type { BackupJobView, BackupsView, RcloneView } from '../../types/api'
import { Button } from '../ui/Button'
import { BackupJobEditor } from './BackupJobEditor'
import { RcloneServices } from './RcloneServices'
import { RecoverySheet } from './RecoverySheet'
import { RestorePanel } from './RestorePanel'
import { VaultSettings } from './VaultSettings'

const inputCls = 'mt-1 h-9 w-full rounded-md border border-line bg-bg-2 px-3 text-sm text-fg outline-none focus:border-accent disabled:opacity-60'
/** Same rule as the server (`backup::MIN_PASSPHRASE`). */
const MIN_PASSPHRASE = 8
/** The state of the jobs is read again this often while the page is open. */
const REFRESH_MS = 15_000

function Pill({ ok, label, help }: { ok: boolean; label: string; help: string }) {
  return (
    <div className={`flex-1 rounded-md border px-3 py-2 ${ok ? 'border-ok/40 bg-ok/10' : 'border-warn/40 bg-warn/10'}`} title={help}>
      <div className={`flex items-center gap-1.5 text-sm font-medium ${ok ? 'text-ok' : 'text-warn'}`}>
        {ok ? <CheckCircle2 className="size-4" aria-hidden /> : <CircleDashed className="size-4" aria-hidden />}
        {label}
      </div>
      <p className="mt-0.5 text-xs text-muted">{help}</p>
    </div>
  )
}

function Rule({ view }: { view: BackupsView }) {
  const r = view.rule_321
  return (
    <div className="space-y-2">
      <h4 className="flex items-center gap-2 text-sm font-medium">
        <ShieldCheck className="size-4" aria-hidden />
        {t('backupJobs.rule321')}
      </h4>
      <div className="flex flex-col gap-2 sm:flex-row">
        <Pill ok={r.copies >= 3} label={t('backupJobs.copies', { n: r.copies })} help={t('backupJobs.copiesHelp')} />
        <Pill ok={r.media >= 2} label={t('backupJobs.media', { n: r.media })} help={t('backupJobs.mediaHelp')} />
        <Pill ok={r.offsite} label={r.offsite ? t('backupJobs.offsiteYes') : t('backupJobs.offsiteNo')} help={t('backupJobs.offsiteHelp')} />
      </div>
      {!r.ok && <p className="text-xs text-muted">{r.copies < 3 ? t('backupJobs.adviceCopies') : r.media < 2 ? t('backupJobs.adviceMedia') : t('backupJobs.adviceOffsite')}</p>}
    </div>
  )
}

function Settings({ view, onSaved }: { view: BackupsView; onSaved: (v: BackupsView) => void }) {
  const [origin, setOrigin] = useState(view.origin)
  const [pass, setPass] = useState('')
  const [again, setAgain] = useState('')
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null)
  useEffect(() => setOrigin(view.origin), [view.origin])
  const dirty = origin !== view.origin || pass !== ''
  const reason = !dirty
    ? t('backupSettings.nothingChanged')
    : !/^[a-z0-9_-]+$/.test(origin)
      ? t('backupJobs.originRule')
      : (!view.has_passphrase || pass !== '') && pass.length < MIN_PASSPHRASE
        ? t('backupSettings.passphraseMINPASSPHRASECharactersAt', { MIN_PASSPHRASE })
        : pass !== again
          ? t('backupSettings.theTwoPassphrasesDiffer')
          : busy
            ? t('backupSettings.pleaseWait')
            : null
  const save = async () => {
    setBusy(true)
    setMessage(null)
    try {
      onSaved(await setBackupSettings(origin, pass || undefined))
      setPass('')
      setAgain('')
      setMessage({ ok: true, text: t('backupSettings.saved') })
    } catch (e) {
      setMessage({ ok: false, text: describeError(e) })
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className="space-y-2">
      <div className="grid gap-3 sm:grid-cols-3">
        <label className="text-sm">
          {t('backupJobs.origin')}
          <input className={inputCls} value={origin} onChange={(e) => setOrigin(e.target.value.toLowerCase())} />
        </label>
        <label className="text-sm">
          {view.has_passphrase ? t('backupSettings.newPassphraseEmptyUnchanged') : t('backupSettings.passphrase')}
          <input type="password" autoComplete="new-password" className={inputCls} value={pass} onChange={(e) => setPass(e.target.value)} />
        </label>
        <label className="text-sm">
          {t('backupSettings.theSameAgain')}
          <input type="password" autoComplete="new-password" className={inputCls} value={again} onChange={(e) => setAgain(e.target.value)} />
        </label>
      </div>
      <p className="text-xs text-muted">{t('backupJobs.passphraseHelp')}</p>
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="primary" icon={<Save className="size-4" />} disabledReason={reason} onClick={() => void save()}>
          {t('common.save')}
        </Button>
        {message && <span className={`text-xs ${message.ok ? 'text-ok' : 'text-err'}`}>{message.text}</span>}
      </div>
    </div>
  )
}

function contentsText(j: BackupJobView): string {
  return [
    j.contents.config && t('backupJobs.contentConfig'),
    j.contents.database && t('backupJobs.contentDatabase'),
    j.contents.videos && t('backupJobs.contentVideos'),
    j.contents.images && t('backupJobs.contentImages'),
  ]
    .filter(Boolean)
    .join(' · ')
}

function JobCard({ job, onView, onEdit, onRestore }: { job: BackupJobView; onView: (v: BackupsView) => void; onEdit: () => void; onRestore: (() => void) | null }) {
  const [busy, setBusy] = useState<string | null>(null)
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null)
  const s = job.status
  const act = async (what: string, f: () => Promise<BackupsView | string>, done: string) => {
    setBusy(what)
    setMessage(null)
    try {
      const r = await f()
      if (typeof r === 'string') setMessage({ ok: true, text: t('backupJobs.testOk', { target: r }) })
      else {
        onView(r)
        setMessage({ ok: true, text: done })
      }
    } catch (e) {
      setMessage({ ok: false, text: describeError(e) })
    } finally {
      setBusy(null)
    }
  }
  const remove = () => {
    if (window.confirm(t('backupJobs.deleteConfirm', { name: job.name }))) void act('delete', () => deleteBackupJob(job.id), t('backupJobs.deleted'))
  }
  const off = !job.enabled ? t('backupJobs.jobOff') : busy ? t('backupSettings.pleaseWait') : null
  return (
    <li className={`space-y-2 rounded-lg border p-3 ${job.alert ? 'border-err/50' : 'border-line'}`}>
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <p className="flex items-center gap-2 text-sm font-medium">
            {job.alert ? <AlertTriangle className="size-4 text-err" aria-hidden /> : job.enabled ? <CheckCircle2 className="size-4 text-ok" aria-hidden /> : <CircleDashed className="size-4 text-muted" aria-hidden />}
            {job.name}
            {!job.enabled && <span className="text-xs text-muted">{t('backupJobs.off')}</span>}
          </p>
          <p className="text-xs text-muted">
            {job.target_label} · {contentsText(job)} · {job.mode === 'instant' ? t('backupJobs.instant') : t('backupJobs.scheduled')}
            {job.offsite ? ` · ${t('backupJobs.offsiteShort')}` : ''}
          </p>
        </div>
        <div className="flex flex-wrap gap-1.5">
          <Button size="sm" icon={<Play className="size-3.5" />} disabledReason={off} onClick={() => void act('run', () => runBackupJob(job.id), t('backupJobs.started'))}>
            {t('backupJobs.runNow')}
          </Button>
          <Button size="sm" icon={<ScanSearch className="size-3.5" />} disabledReason={off ?? (s?.running ? t('backupJobs.running') : null)} onClick={() => void act('verify', () => verifyBackupJob(job.id), t('backupJobs.verifyStarted'))}>
            {t('backupJobs.verifyNow')}
          </Button>
          {onRestore && (
            <Button size="sm" icon={<RotateCcw className="size-3.5" />} disabledReason={busy ? t('backupSettings.pleaseWait') : null} onClick={onRestore}>
              {t('backupJobs.restore')}
            </Button>
          )}
          <Button size="sm" icon={<Wifi className="size-3.5" />} disabledReason={busy ? t('backupSettings.pleaseWait') : null} onClick={() => void act('test', () => testBackupJob(job.id).then((r) => r.target), '')}>
            {t('backupJobs.test')}
          </Button>
          <Button size="sm" icon={<Pencil className="size-3.5" />} disabledReason={busy ? t('backupSettings.pleaseWait') : null} onClick={onEdit}>
            {t('common.edit')}
          </Button>
          <Button size="sm" variant="danger" icon={<Trash2 className="size-3.5" />} disabledReason={busy ? t('backupSettings.pleaseWait') : null} onClick={remove}>
            {t('common.delete')}
          </Button>
        </div>
      </div>
      {job.alert && <p className="text-xs text-err">{job.alert}</p>}
      {s?.deletes_blocked && (
        <div className="flex flex-wrap items-center gap-2 rounded-md border border-warn/50 bg-warn/10 p-2 text-xs text-warn">
          <span className="flex-1">{s.deletes_blocked}</span>
          <Button size="sm" disabledReason={busy ? t('backupSettings.pleaseWait') : null} onClick={() => void act('confirm', () => confirmBackupDeletes(job.id), t('backupJobs.confirmed'))}>
            {t('backupJobs.confirmDeletes')}
          </Button>
        </div>
      )}
      {s && (
        <dl className="grid gap-x-4 gap-y-0.5 text-xs text-muted sm:grid-cols-2">
          <div>
            {t('backupJobs.lastSuccess')} {s.last_success_ms ? formatDateTime(s.last_success_ms) : t('backupJobs.never')}
            {s.running ? ` · ${t('backupJobs.running')}` : ''}
          </div>
          <div>{t('backupJobs.onTarget', { files: s.sent_files, size: formatBytes(s.sent_bytes) })}</div>
          {s.pending_files > 0 && <div>{t('backupJobs.pending', { files: s.pending_files, size: formatBytes(s.pending_bytes) })}</div>}
          {s.rate_bps > 0 && <div>{t('backupJobs.rate', { rate: formatBytes(s.rate_bps) })}</div>}
          {s.free_bytes !== null && <div>{t('backupJobs.free', { size: formatBytes(s.free_bytes) })}</div>}
          {s.next_pass_ms !== null && <div>{t('backupJobs.next', { at: formatDateTime(s.next_pass_ms) })}</div>}
          <div className={s.verify_problem ? 'text-err sm:col-span-2' : ''}>
            {t('backupJobs.lastVerify')} {s.last_verify_ms ? formatDateTime(s.last_verify_ms) : t('backupJobs.never')}
            {s.last_verify_ms ? ` · ${s.verify_problem ?? t('backupJobs.verifyOk')}` : ''}
          </div>
          {s.unbackable.length > 0 && <div className="text-warn sm:col-span-2">{t('backupJobs.unbackable', { cameras: s.unbackable.join(', ') })}</div>}
          {s.last_error && !job.alert && <div className="text-err sm:col-span-2">{s.last_error}</div>}
        </dl>
      )}
      {message && message.text && <p className={`text-xs ${message.ok ? 'text-ok' : 'text-err'}`}>{message.text}</p>}
    </li>
  )
}

/** Paramètres → Sauvegarde: the backup jobs, the 3-2-1 rule, the recovery sheet. */
export function BackupJobs({ blocked, restore, rclone }: { blocked: string | null; restore: boolean; rclone: boolean }) {
  const loaded = useAsync(async () => (blocked ? null : await getBackups()), [blocked])
  // The online services, when rclone works on the server.
  const [services, setServices] = useState<RcloneView | null>(null)
  const readServices = () => {
    if (rclone && !blocked) getRclone().then(setServices, (e) => setServices({ available: true, problem: describeError(e), remotes: [] }))
  }
  useEffect(() => readServices(), [rclone, blocked])
  const remotes = rclone ? { available: services?.available ?? false, names: services?.remotes.map((r) => r.name) ?? [] } : { available: false, names: [] }
  const [view, setView] = useState<BackupsView | null>(null)
  const [editing, setEditing] = useState<BackupJobView | 'new' | null>(null)
  const [sheet, setSheet] = useState(false)
  const [restoring, setRestoring] = useState<{ id: string; name: string } | 'open' | null>(null)
  // Cameras received from another RustNVR are not backed up from here.
  const cameras = useLive((s) => s.cameras)
    .filter((c) => !c.received_from)
    .map((c) => ({ id: c.id, name: c.name ?? c.id }))
  useEffect(() => {
    if (loaded.data) setView(loaded.data)
  }, [loaded.data])
  // The state of the jobs moves: read again while the page is open.
  useEffect(() => {
    if (blocked) return
    const timer = window.setInterval(() => {
      getBackups().then(setView, () => undefined)
    }, REFRESH_MS)
    return () => window.clearInterval(timer)
  }, [blocked])

  if (blocked) return <p className="text-sm text-muted">{blocked}</p>
  if (loaded.error) return <p className="text-sm text-err">{describeError(loaded.error)}</p>
  if (!view) return <p className="text-sm text-muted">{t('common.loading')}</p>

  return (
    <div className="space-y-5">
      <div className="space-y-1">
        <h3 className="text-sm font-medium">{t('backupJobs.title')}</h3>
        <p className="text-xs text-muted">{t('backupJobs.intro')}</p>
      </div>
      <Rule view={view} />
      <Settings view={view} onSaved={setView} />
      <div className="flex flex-wrap gap-2">
        <Button icon={<KeyRound className="size-4" />} disabledReason={!view.has_key ? t('backupJobs.saveFirst') : null} onClick={() => setSheet(true)}>
          {t('backupJobs.recoverySheet')}
        </Button>
        {restore && (
          <Button icon={<FolderOpen className="size-4" />} disabledReason={restoring ? t('backupJobs.restoring') : null} onClick={() => setRestoring('open')}>
            {t('backupJobs.openBackup')}
          </Button>
        )}
        <Button variant="primary" icon={<Plus className="size-4" />} disabledReason={!view.has_passphrase ? t('backupJobs.saveFirst') : editing ? t('backupJobs.editing') : null} onClick={() => setEditing('new')}>
          {t('backupJobs.add')}
        </Button>
      </div>
      {sheet && <RecoverySheet onClose={() => setSheet(false)} />}
      {restoring && <RestorePanel key={restoring === 'open' ? 'open' : restoring.id} job={restoring === 'open' ? null : restoring} destinations={view.destinations} remotes={remotes} onClose={() => setRestoring(null)} />}
      {editing && (
        <BackupJobEditor
          initial={editing === 'new' ? null : editing}
          view={view}
          cameras={cameras}
          remotes={remotes}
          onCancel={() => setEditing(null)}
          onSaved={(v) => {
            setView(v)
            setEditing(null)
          }}
        />
      )}
      {view.jobs.length === 0 ? (
        <p className="text-sm text-muted">{t('backupJobs.none')}</p>
      ) : (
        <ul className="space-y-2">
          {view.jobs.map((j) => (
            <JobCard key={j.id} job={j} onView={setView} onEdit={() => setEditing(j)} onRestore={restore ? () => setRestoring({ id: j.id, name: j.name }) : null} />
          ))}
        </ul>
      )}
      {services && <RcloneServices view={services} onChanged={readServices} />}
      <VaultSettings />
    </div>
  )
}
