import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { MonthSelect } from './MonthSelect';
import {
  archiveName, dateTime, duration, final, periodLabel, sizeLabel, sumDuration,
  type ArchiveKind, type Category, type MonthTotal, type Project, type ScanAction, type Snapshot, type Status, type Totals, type Video,
} from './types';

export function FolderIcon({ small = false }: { small?: boolean }) {
  return <span aria-hidden="true" className={`wb-folder-icon${small ? ' wb-folder-small' : ''}`} />;
}

export function MonthPicker({ month, current, onChange, annual, onAnnual }: {
  month: string; current: string; onChange: (month: string) => void; annual: boolean; onAnnual: (next: boolean) => void;
}) {
  const shift = (direction: number) => {
    const [year, monthNumber] = month.split('-').map(Number);
    const date = new Date(year, monthNumber - 1 + direction, 1);
    onChange(`${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}`);
  };
  return <div className="wb-month-picker">
    <div className="wb-month-step">
      <button aria-label="上个月" onClick={() => shift(-1)} disabled={month === '1900-01'}>‹</button>
      <MonthSelect value={month} onChange={onChange} centered />
      <button aria-label="下个月" onClick={() => shift(1)} disabled={month === '9999-12'}>›</button>
    </div>
    <div className="wb-month-actions">
      <button onClick={() => { onChange(current); onAnnual(false); }} disabled={month === current && !annual}>回到本月</button>
      <button aria-pressed={annual} className={annual ? 'wb-button-selected' : ''} onClick={() => onAnnual(!annual)}>{annual ? '月度视图' : '年度汇总'}</button>
    </div>
  </div>;
}

export function ScanBar({ data, status, action, configure, busy }: {
  data: Snapshot; status: Status['scan'] | undefined; action: (action: ScanAction) => void; configure: () => void; busy: boolean;
}) {
  const phase = status?.phase;
  const isScanning = phase === 'running' || phase === 'pausing' || phase === 'stopping';
  const hasCheckpoint = phase === 'paused' || phase === 'failed';
  const label = phase === 'running' ? '正在扫描' : phase === 'pausing' ? '正在保存进度' : phase === 'stopping' ? '正在停止'
    : phase === 'paused' ? '扫描已暂停' : phase === 'stopped' ? '扫描已停止' : phase === 'failed' ? '扫描未完成' : '扫描完成';
  return <section className="wb-panel wb-scan" aria-labelledby="wb-scan-title">
    <div className="wb-row wb-space">
      <div className="wb-scan-info">
        <FolderIcon small />
        <div><h2 id="wb-scan-title">项目扫描</h2>
          <p><strong>{data.roots.length ? `指定范围 · ${data.roots.length} 个位置` : '全部本地磁盘'}</strong>
            <span className="wb-separator" />{data.lastScan ? `上次扫描 ${dateTime(data.lastScan)}` : '尚未扫描'}</p></div>
      </div>
      <div className="wb-row wb-actions">
        <button onClick={configure} disabled={isScanning || busy}>调整范围</button>
        <button className="primary" onClick={() => action('start')} disabled={isScanning || busy}>识别制作项目</button>
      </div>
    </div>
    {phase && phase !== 'idle' && <div className="wb-scan-status" aria-label="扫描进度">
      <div className="wb-row wb-space">
        <div role="status"><strong>{label}</strong><p>{status?.checked.toLocaleString('zh-CN')} 个文件夹 · 识别 {status?.classified} 个位置
          {status?.skipped ? ` · 跳过 ${status.skipped} 处不可访问的位置` : ''}{isScanning && status?.currentRoot ? ` · ${status.currentRoot}` : ''}</p></div>
        <div className="wb-row wb-actions">
          {phase === 'running' && <button onClick={() => action('pause')} disabled={busy}>暂停</button>}
          {hasCheckpoint && <button onClick={() => action('resume')} disabled={busy}>继续扫描</button>}
          {(phase === 'running' || hasCheckpoint) && <button onClick={() => action('stop')} disabled={busy}>停止</button>}
        </div>
      </div>
      {isScanning && <progress className="wb-progress" aria-label="目录扫描进行中" />}
      {status?.error && <p className="wb-error" role="alert">{status.error}</p>}
    </div>}
  </section>;
}

const measures = [
  { key: 'projects', label: '项目数', caption: '本月项目' },
  { key: 'works', label: '作品数', caption: '已记录作品' },
  { key: 'durationSeconds', label: '时长', caption: '已知成片时长' },
  { key: 'reworks', label: '返工', caption: '返工次数' },
] as const;
type Measure = typeof measures[number]['key'];

function trendValue(metric: Measure, value: number | null) {
  return metric === 'durationSeconds' ? duration(value) : value?.toLocaleString('zh-CN') ?? '—';
}

const sum = (months: MonthTotal[]): Totals => ({
  projects: months.reduce((v, m) => v + m.totals.projects, 0),
  works: months.reduce((v, m) => v + m.totals.works, 0),
  durationSeconds: months.some(m => m.totals.durationSeconds != null) ? months.reduce((v, m) => v + (m.totals.durationSeconds ?? 0), 0) : null,
  unknownDurations: months.reduce((v, m) => v + m.totals.unknownDurations, 0),
  reworks: months.reduce((v, m) => v + m.totals.reworks, 0),
});

export function Dashboard({ data, annual, onMonth }: { data: Snapshot; annual: boolean; onMonth: (month: string) => void }) {
  const [metric, setMetric] = useState<Measure>('projects');
  const totals = annual ? sum(data.year) : data.totals;
  const timeline = annual ? data.year : data.trend;
  const maximum = Math.max(1, ...timeline.map(item => item.totals[metric] ?? 0));
  const previous = data.trend.at(-2)?.totals[metric];
  const current = data.totals[metric];
  const change = previous && current != null ? ((current / previous - 1) * 100).toFixed(0) : null;
  const selectedMeasure = measures.find(measure => measure.key === metric)!;
  return <section className="wb-panel wb-dashboard" aria-label={annual ? '年度工作概览' : '月度工作概览'}>
    <div className="wb-dashboard-title"><div><h2>{annual ? `${data.month.slice(0, 4)} 年工作概览` : '本月工作概览'}</h2>
      <p>{annual ? '按月查看这一年的工作量' : periodLabel(data.month)}</p></div>
      {!annual && change !== null && <span className="wb-comparison">{selectedMeasure.label}较上月 {+change > 0 ? '+' : ''}{change}%</span>}
    </div>
    <div className="wb-metrics">{measures.map(({ key, caption }) => <div className="wb-metric" key={key}>
      <span>{annual && key === 'projects' ? '年度项目' : caption}</span>
      <strong>{trendValue(key, totals[key])}</strong>
      {key === 'durationSeconds' && totals.unknownDurations > 0 && <small>{totals.unknownDurations} 条时长未记录</small>}
    </div>)}</div>
    <div className="wb-chart-label wb-row wb-space">
      <h3>{annual ? '全年工作量' : '近半年工作量'}</h3>
      <div className="wb-segment" aria-label="图表统计指标">{measures.map(({ key, label }) => <button
        key={key} aria-pressed={metric === key} onClick={() => setMetric(key)}>{label}</button>)}</div>
    </div>
    <div className={`wb-chart${annual ? ' wb-chart-annual' : ''}`} aria-label="按月份查看">
      {timeline.map(item => {
        const value = item.totals[metric];
        return <button key={item.month} className="wb-bar-item" aria-current={item.month === data.month ? 'date' : undefined}
          aria-label={`${periodLabel(item.month)} ${selectedMeasure.label} ${trendValue(metric, value)}`} onClick={() => onMonth(item.month)}>
          <span className="wb-bar-box"><span className="wb-bar-value">{trendValue(metric, value)}</span>
            <span className="wb-bar" style={{ '--wb-bar-size': `${51 * (value ?? 0) / maximum}px` } as CSSProperties} />
          </span><span>{+item.month.slice(5)} 月</span>
        </button>;
      })}
    </div>
  </section>;
}

export function TypeOverview({ data, selected, onSelect, edit }: {
  data: Snapshot; selected: string; onSelect: (id: string) => void; edit: () => void;
}) {
  return <section className="wb-panel wb-types">
    <div className="wb-row wb-space"><h2>工作类型分布</h2><button onClick={edit}>管理分类</button></div>
    {data.categories.map(category => {
      const count = data.byType.find(item => item.id === category.id)?.totals.projects ?? 0;
      return <button className="wb-type-row" aria-pressed={selected === category.id} key={category.id}
        style={{ '--wb-type': category.color, '--wb-width': `${(count / Math.max(data.totals.projects, 1)) * 100}%` } as CSSProperties}
        onClick={() => onSelect(selected === category.id ? '' : category.id)}>
        <span className="wb-type-dot" /><span>{category.name}</span><span className="wb-type-track"><i /></span><b>{count} 项</b>
      </button>;
    })}
  </section>;
}

export function Cover({ video }: { video?: Video }) {
  const ref = useRef<HTMLDivElement>(null);
  const [image, setImage] = useState<string | null>(null);
  useEffect(() => {
    setImage(null);
    if (!video || !ref.current) return;
    let active = true;
    const observer = new IntersectionObserver(entries => {
      if (!entries.some(entry => entry.isIntersecting)) return;
      observer.disconnect();
      void invoke<string | null>('workbench_thumbnail', { id: video.id }).then(result => { if (active) setImage(result); }).catch(() => {});
    }, { rootMargin: '80px' });
    observer.observe(ref.current);
    return () => { active = false; observer.disconnect(); };
  }, [video?.id, video?.path]);
  return <div ref={ref} className="wb-cover" aria-hidden="true">
    {image ? <img src={image} alt="" /> : video ? <span className="wb-video-glyph">▶</span> : <FolderIcon />}
    {image && <span className="wb-cover-play">▶</span>}
  </div>;
}

export function ProjectCard({ drafts, project, month, category, selection, checked, onCheck, open, add, play, remove, list }: {
  drafts?: number; project: Project; month: string; category: Category; selection: boolean; checked: boolean; list: boolean;
  onCheck: () => void; open: () => void; add: () => void; play: (video: Video) => void; remove: () => void;
}) {
  const works = project.works.filter(work => (work.monthOverride ?? project.month) === month);
  const videos = works.flatMap(work => final(work) ?? []);
  const summary = [project.created?.slice(5), project.details.publication.platform,
    project.month !== month ? '历史项目' : ''].filter(Boolean).join(' · ');
  return <article className={`wb-project${checked ? ' wb-project-selected' : ''}`} data-wb-project={project.id}
    style={{ '--wb-type': category.color } as CSSProperties} draggable={!selection} onDragStart={event => {
      event.dataTransfer.setData('application/x-fusion-workbench-project', project.id);
      event.dataTransfer.effectAllowed = 'move';
    }}>
    {selection && <input className="wb-card-check" type="checkbox" checked={checked} onChange={onCheck} aria-label={`选中 ${project.name}`} />}
    {!list && <button className="wb-card-cover" aria-label={videos.length ? `播放 ${videos[0].name}` : `查看 ${project.name}`}
      onClick={videos.length ? () => play(videos[0]) : open}><Cover video={videos[0]} /></button>}
    <div className="wb-project-content">
      <div className="wb-row wb-project-title">
        <button className="wb-project-name" onClick={open}>{project.name}</button>
        <button type="button" className="wb-mini wb-delete-project" onClick={remove}
          aria-label={`删除项目「${project.name}」`} title="从工作台删除项目，保留本地文件">删除</button>
      </div>
      {!!drafts && <p className="wb-drafts">{!project.works.length && '待定稿 · '}样片 {drafts} 版</p>}
      {summary && <p>{summary}</p>}
      <div className="wb-row wb-space wb-card-meta">
        <span>{videos.length ? `${videos.length} 条样片` : '尚未添加样片'}
          {works.length > videos.length ? ` · ${works.length} 条作品` : ''}
          {sumDuration(works) != null ? ` · ${duration(sumDuration(works))}` : ''}</span>
        <button onClick={add} className="wb-mini" aria-label={`为 ${project.name} 添加样片`}>＋ 样片</button>
      </div>
    </div>
  </article>;
}

export function ExportPanel({ data, status, busy, replace, start, cancel, open }: {
  data: Snapshot; status: Status['export'] | undefined; busy: boolean; replace: () => void;
  start: (kind: ArchiveKind) => void; cancel: () => void; open: (id: string) => void;
}) {
  const running = status?.phase === 'running';
  const result = status?.result?.month === data.month ? status.result : undefined;
  return <section className="wb-panel wb-export">
    <div className="wb-row wb-space">
      <div className="wb-export-path"><h2>月报与样片</h2><p title={data.destination ?? undefined}>{data.destination ?? '首次导出时选择保存位置'}</p></div>
      <button onClick={replace} disabled={running || busy}>{data.destination ? '更改位置' : '选择位置'}</button>
    </div>
    <div className="wb-row wb-space wb-export-actions">
      <p>按工作类型和项目生成文件夹，可直接压缩该文件夹。</p>
      <div className="wb-row wb-actions">
        {(Object.keys(archiveName) as ArchiveKind[]).map(kind => <button key={kind} className={kind === 'full' ? 'primary' : ''}
          disabled={running || busy} onClick={() => start(kind)}>{archiveName[kind]}</button>)}
      </div>
    </div>
    {running && <div className="wb-job">
      <div className="wb-row wb-space"><p role="status">{status.description}{status.total ? ` · ${sizeLabel(status.done)} / ${sizeLabel(status.total)}` : ''}</p><button onClick={cancel}>取消导出</button></div>
      <progress className="wb-progress" value={status.total ? status.done : undefined} max={status.total || undefined} aria-label="导出进度" />
    </div>}
    {status?.error && <p role={status.phase === 'cancelled' ? 'status' : 'alert'} className={status.phase === 'cancelled' ? 'wb-muted' : 'wb-error'}>{status.error}</p>}
    {result && <div className="wb-job wb-row wb-space"><div role="status"><strong>已保存</strong><p>{result.path}</p></div>
      <button onClick={() => open(result.id)}>打开结果目录</button></div>}
    {!!data.exports.length && <details className="wb-history"><summary>归档历史 · {data.exports.length} 次</summary>
      {data.exports.map(record => <div className="wb-row wb-space" key={record.id}>
        <span title={record.path}>{dateTime(record.at)} · {archiveName[record.kind]}<small>{record.path}</small></span>
        <button onClick={() => open(record.id)}>打开位置</button>
      </div>)}
    </details>}
  </section>;
}
