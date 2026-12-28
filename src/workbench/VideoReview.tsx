import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { RecordSelector } from '../RecordSelector';
import { duration, sizeLabel, type Video, type ProjectIndex } from './types';
import './video-review.css';

type Row = {
  video: Video; project: string; group: string; role: string; reason: string;
  candidate: string | null; work: string | null; recommended: boolean; date: string;
  modifiedText: string; copies: string[]; offline: boolean;
};
type Target = { project: string; name: string; id: string };
type Review = {
  serial: number; revision: number; running: boolean; roots: string[]; automatic: boolean; paused: boolean; rules: number;
  rows: Row[] | null; targets: Target[] | null; issues: string[]; error: string | null; pending: number;
  results: { id: string; error: string | null }[]; scanned: number; sampled: number; watching: boolean;
};
type Choice = {
  checked: boolean; project: string; kind: string; date: string; work: string;
};
type Props = {
  revision: number; projects: ProjectIndex[]; disabled: boolean; visible: boolean;
  choose: () => Promise<string[]>; refresh: () => Promise<unknown>;
  updateDrafts: (counts: Record<string, number>) => void;
};

const roles: Record<string, string> = {
  new: '推荐交付', review: '待核对', draft: '待定稿', rework: '可能返工', history: '历史版本',
  pending: '检查中', ignored: '已忽略', delivered: '已收录',
};
const actions = [
  { value: 'new', label: '独立成片' }, { value: 'rework', label: '返工交付' },
  { value: 'draft', label: '保留为样片' }, { value: 'version', label: '归为历史版本' },
  { value: 'ignore', label: '忽略此文件' },
];
const defaults = (r: Row): Choice => ({
  checked: r.recommended, project: r.project, date: r.date, work: r.work || '',
  kind: r.role === 'rework' || r.role === 'draft' ? r.role : 'new',
});
const locked = (r: Row) => !!r.candidate || r.role === 'delivered' || r.role === 'pending' || r.offline;
const pageSize = 24;

export function VideoReview({ revision, projects, visible, disabled, choose, refresh, updateDrafts }: Props) {
  const [review, setReview] = useState<Review>();
  const [rows, setRows] = useState<Row[]>([]);
  const [targets, setTargets] = useState<Target[]>([]);
  const [choices, setChoices] = useState<Record<string, Choice>>({});
  const [open, setOpen] = useState(false);
  const [settings, setSettings] = useState(false);
  const [filter, setFilter] = useState('inbox');
  const [query, setQuery] = useState('');
  const [page, setPage] = useState(0);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  const [remember, setRemember] = useState(true);
  const [batchMonth, setBatchMonth] = useState('');
  const last = useRef(-1);
  const performing = useRef(false);
  const request = useRef(0);

  useEffect(() => {
    if (review && review.revision > revision) {
      void refresh().catch(cause => setError(String(cause)));
    }
  }, [review?.revision, revision]);

  function receive(next: Review) {
    if (!next || next.serial < last.current) return;
    last.current = next.serial;
    setReview(prev => !next.rows && prev?.serial === next.serial && prev.pending === next.pending
      && prev.revision === next.revision && prev.paused === next.paused && !next.error ? prev : next);
    if (next.targets) setTargets(next.targets);
    if (next.rows) {
      setRows(next.rows);
      const counts: Record<string, number> = {};
      for (const r of next.rows) if (r.project && r.role === 'draft') counts[r.project] = (counts[r.project] || 0) + 1;
      updateDrafts(counts);
    }
  }
  useEffect(() => {
    let active = true;
    let polling = false;
    async function poll(activate = false) {
      if (polling || performing.current) return;
      polling = true;
      const token = request.current;
      try {
        const action = activate || last.current < 0 ? { type: 'activate' } : { type: 'poll', since: last.current };
        const next = await invoke<Review>('workbench_review', { action });
        if (active && request.current === token) receive(next);
      } catch (cause) {
        if (active) setError(String(cause));
      } finally { polling = false; }
    }
    void poll(true);
    const timer = window.setInterval(() => void poll(), 1000);
    return () => { active = false; window.clearInterval(timer); };
  }, []);

  async function act(type: string, args: Record<string, unknown> = {}) {
    if (performing.current || disabled) return;
    request.current++;
    performing.current = true;
    setBusy(true);
    setError(''); setNotice('');
    try {
      const next = await invoke<Review>('workbench_review', { action: { type, ...args } });
      receive(next);
      if (type === 'confirm') {
        const failed = next.results.filter(r => r.error);
        const done = next.results.filter(r => !r.error);
        setNotice('已保存 ' + done.length + ' 项' + (failed.length ? '，另有 ' + failed.length + ' 项未保存' : ''));
        setError(failed.map(f => (rows.find(r => r.video.id === f.id)?.video.name || '候选') + ' · ' + f.error).join(' / '));
        setChoices(prev => {
          const copy = { ...prev };
          for (const item of done) delete copy[item.id];
          return copy;
        });
        setBatchMonth('');
        await refresh();
      }
    } catch (cause) { setError(String(cause)); }
    finally { performing.current = false; setBusy(false); }
  }

  const choice = (r: Row) => choices[r.video.id] ?? defaults(r);
  function change(r: Row, edit: Partial<Choice>) {
    setChoices(prev => ({ ...prev, [r.video.id]: { ...(prev[r.video.id] ?? defaults(r)), ...edit } }));
  }
  function selectVersion(r: Row) {
    setChoices(prev => {
      const copy = { ...prev };
      for (const item of rows.filter(x => x.group === r.group)) {
        copy[item.video.id] = { ...choice(item), checked: item === r, kind: 'new' };
      }
      return copy;
    });
  }
  const selected = rows.filter(r => !locked(r) && choice(r).checked);
  const items = selected.map(r => {
    const c = choice(r);
    const linked = c.kind === 'version' && c.work.startsWith('link/');
    return { id: r.video.id, project: c.project, kind: c.kind, date: c.date, remember,
      work: !linked && (c.kind === 'version' || c.kind === 'rework') ? c.work : null,
      link: linked ? c.work.slice(5) : null };
  });
  const invalid = items.some(i => (i.kind !== 'ignore' && !projects.some(p => p.id === i.project)) || (['new', 'rework'].includes(i.kind) && !i.date)
    || (['version', 'rework'].includes(i.kind) && !i.work && !i.link)
    || (i.link && !items.some(o => o.id === i.link && o.project === i.project && o.kind === 'new')));
  const months = new Map<string, { count: number; seconds: number; unknown: number; reworks: number }>();
  for (const r of selected) {
    const { kind, date } = choice(r);
    if (kind !== 'new' && kind !== 'rework') continue;
    const key = date.slice(0, 7) || '未选月份';
    const info = months.get(key) || { count: 0, seconds: 0, unknown: 0, reworks: 0 };
    if (kind === 'rework') info.reworks++;
    else {
      info.count++;
      if (r.video.durationSeconds == null) info.unknown++;
      else info.seconds += r.video.durationSeconds;
    }
    months.set(key, info);
  }

  const groups = new Map<string, Row[]>();
  for (const r of rows) {
    const list = groups.get(r.group) ?? [];
    list.push(r); groups.set(r.group, list);
  }
  const names = new Map(projects.map(p => [p.id, p.name]));
  const owner = (r: Row) => r.candidate || names.get(choice(r).project) || '待分配项目';
  const inbox = (r: Row) => ['new', 'review', 'rework', 'pending'].includes(r.role);
  const dispute = (r: Row) => ['review', 'rework'].includes(r.role);
  const filtered = Array.from(groups.values()).filter(group => group.some(r =>
    (filter === 'all' || (filter === 'inbox' ? inbox(r) : filter === 'review' ? dispute(r) : filter === 'selected' ? choice(r).checked : r.role === filter))
    && (!query.trim() || [owner(r), r.video.path].some(v => v.toLowerCase().includes(query.trim().toLowerCase())))))
    .sort((a, b) => owner(a[0]).localeCompare(owner(b[0]), 'zh-CN'));
  const current = Math.min(page, Math.max(0, Math.ceil(filtered.length / pageSize) - 1));
  const paused = review?.paused;
  const running = !!review?.running;
  const inactive = busy || disabled;
  const roots = review?.roots || [];
  const configure = (paths: string[], automatic = review?.automatic ?? false) => void act('configure', { roots: paths, automatic });
  const field = (r: Row) => !locked(r) && !running;
  function renderRow(r: Row, secondary = false) {
    const v = r.video;
    const c = choice(r);
    const targetOptions = targets.filter(t => t.project === c.project).map(t => ({ value: t.id, label: t.name }));
    if (c.kind === 'version') for (const i of selected) {
      if (i !== r && choice(i).project === c.project && choice(i).kind === 'new') {
        targetOptions.push({ value: 'link/' + i.video.id, label: '本批 · ' + i.video.name });
      }
    }
    return <div key={v.id} className={'wb-review-item' + (c.checked && field(r) ? ' is-chosen' : '')}>
      <div className="wb-row wb-actions">
        {field(r) && <input aria-label={'选择 ' + v.name} type="checkbox" disabled={inactive} checked={c.checked}
          onChange={e => change(r, { checked: e.target.checked })} />}
        <span className={'wb-review-role role-' + r.role}>{r.offline ? '原版不可用' : roles[r.role]}</span>
        <strong title={v.path}>{v.name}</strong>
        <span className="wb-muted">{duration(v.durationSeconds)} {v.width && v.height ? ' · ' + v.width + ' × ' + v.height : ''}</span>
        {!r.offline && r.role !== 'pending' && <button className="wb-mini" onClick={() =>
          void invoke('workbench_open', { kind: 'candidate', id: v.id }).catch(cause => setError(String(cause)))}>播放</button>}
        <button disabled={inactive || r.offline} onClick={() => void act('reveal', { id: v.id })}>定位</button>
      </div>
      <p>{r.reason} · {r.modifiedText || '修改时间未知'} · {sizeLabel(v.size)}</p>
      <details><summary>文件位置{r.copies.length > 0 && ' · 已折叠 ' + r.copies.length + ' 份副本'}</summary>
        {[v.path, ...r.copies].map(path => <p key={path}>{path}</p>)}</details>
      {field(r) && <div className="wb-row wb-actions wb-review-edit">
        <RecordSelector compact closeOnSelect label={'所属项目 ' + v.name} value={c.project}
          options={[{ value: '', label: '选择项目' }, ...projects.map(p => ({ value: p.id, label: p.name, detail: p.month ?? undefined }))]}
          onChange={project => change(r, { project, work: '', checked: !!project })} />
        <RecordSelector compact closeOnSelect label={'处理方式 ' + v.name} value={c.kind} options={actions}
          onChange={kind => change(r, { kind, checked: true, work: r.work || '' })} />
        {['rework', 'version'].includes(c.kind) && <RecordSelector compact closeOnSelect label={'对应作品 ' + v.name} value={c.work}
          options={[{ value: '', label: '选择对应作品' }, ...targetOptions]} onChange={work => change(r, { work, checked: true })} />}
        {['new', 'rework'].includes(c.kind) && <label>{c.kind === 'new' ? '统计月' : '返工日'}
          <input type={c.kind === 'new' ? 'month' : 'date'} aria-label={'统计日期 ' + v.name}
            value={c.kind === 'new' ? c.date.slice(0, 7) : c.date} onChange={e => change(r, {
              date: e.target.value && e.target.value + (c.kind === 'new' ? '-01' : ''), checked: true,
            })} /></label>}
        {secondary && <><button onClick={() => selectVersion(r)}>改选此版</button>
          <button onClick={() => change(r, { kind: 'new', checked: true })}>拆为独立成片</button></>}
      </div>}
    </div>;
  }

  return <section hidden={!visible} className="wb-panel wb-review" aria-label="样片与成片核对">
    <div className="wb-row wb-space wb-actions">
      <div><h2>成片核对 <small>全部月份</small></h2>
        <p>{paused ? '已暂停，保留上次结果' : running ? '正在筛选视频' + (review?.pending ? ' · 还需检查 ' + review.pending + ' 份' : '…')
          : rows.length ? '推荐 ' + rows.filter(r => r.recommended).length + ' · 待核对 ' + rows.filter(dispute).length + ' · 样片 ' + rows.filter(r => r.role === 'draft').length
          : '识别项目时自动查找样片和成片'}{review?.watching && !paused && ' · 正在监听'}</p></div>
      <div className="wb-row wb-actions">
        <button disabled={inactive} onClick={() => void act(running && !paused ? 'pause' : 'scan')}>{paused ? '继续筛选' : running ? '暂停筛选' : '筛选视频'}</button>
        <button aria-expanded={settings} onClick={() => setSettings(!settings)}>导出目录</button>
        <button aria-expanded={open} onClick={() => setOpen(!open)}>{open ? '收起核对' : '核对视频'}</button>
      </div>
    </div>
    {settings && <div className="wb-review-settings">
      <strong>公共导出目录</strong><p>除了项目文件夹，还会查找这些位置。这里填写剪辑软件导出视频的位置。</p>
      {roots.map(path => <div className="wb-row wb-space" key={path}><span>{path}</span>
        <button disabled={inactive} onClick={() => configure(roots.filter(x => x !== path))}>移除</button></div>)}
      <div className="wb-row wb-actions">
        <button disabled={inactive} onClick={async () => { const add = await choose(); if (add.length) configure(Array.from(new Set([...roots, ...add]))); }}>添加导出目录</button>
        <label><input type="checkbox" disabled={inactive} checked={review?.automatic ?? false}
          onChange={e => configure(roots, e.target.checked)} /> 自动跟踪视频变化</label>
        {review?.automatic && !paused && !running && <button disabled={inactive} onClick={() => void act('pause')}>暂停监听</button>}
        {!!review?.rules && <button disabled={inactive} onClick={() => {
          if (window.confirm('清除本机的归属规则？已确认的记录将保留。')) void act('forget');
        }}>忘记归属规则 ({review.rules})</button>}
      </div>
    </div>}
    {review?.issues.map((s, i) => <p key={i} className="wb-review-warning">{s}</p>)}
    {(error || review?.error) && <p role="alert" className="wb-error">{error || review?.error}</p>}
    {notice && <p role="status">{notice}</p>}
    {open && <>
      <div className="wb-row wb-actions wb-review-tools">
        <div className="wb-segment wb-row wb-actions">
          {[['inbox', '待处理'], ['review', '有争议'], ['draft', '样片'], ['selected', '已勾选'], ['all', '全部记录']].map(([key, label]) =>
            <button key={key} aria-pressed={filter === key} onClick={() => { setFilter(key); setPage(0); }}>{label}</button>)}
        </div>
        <input type="search" placeholder="搜索项目或文件名" aria-label="搜索待核对视频" value={query}
          onChange={e => { setQuery(e.target.value); setPage(0); }} />
        <button disabled={inactive || running} onClick={() => setChoices({})}>恢复推荐</button>
        {!!selected.length && <button disabled={inactive || running} onClick={() => {
          setChoices(Object.fromEntries(rows.map(r => [r.video.id, { ...choice(r), checked: false }])));
        }}>取消全部勾选</button>}
      </div>
      <p>按修改日期推荐同一作品的最新成片。归为历史版本可合并到指定作品，确认时包含所有月份和分页的勾选项。</p>
    </>}
    {!!selected.length && !running && <div className="wb-review-commit wb-row wb-space wb-actions">
      <div>{Array.from(months).sort(([a], [b]) => a.localeCompare(b)).map(([m, t]) =>
        <div key={m}><strong>{m}</strong> · 新增 {t.count} 条 · {t.seconds} 秒{t.unknown ? '，另有 ' + t.unknown + ' 条时长未知' : ''} · 返工 {t.reworks} 次</div>)}
        {invalid && <p>请补全已勾选项的项目、日期或对应作品。</p>}
        {open && <div className="wb-row wb-actions">
          {selected.length > 1 && <RecordSelector compact closeOnSelect label="更改勾选项的归属" value=""
            options={[{ value: '', label: '批量指定项目' }, ...projects.map(p => ({ value: p.id, label: p.name }))]}
            onChange={project => { if (project) for (const r of selected) change(r, { project, work: '' }); }} />}
          <label>批量改月 <input type="month" aria-label="批量修改成片月份" value={batchMonth} onChange={e => {
            const m = e.target.value; setBatchMonth(m);
            if (m) for (const r of selected) if (choice(r).kind === 'new') change(r, { date: m + '-01' });
          }} /></label>
          <label><input type="checkbox" checked={remember} onChange={e => setRemember(e.target.checked)} /> 记住本次归属</label>
        </div>}</div>
      <button className="primary" disabled={inactive || invalid} onClick={() => void act('confirm', { items })}>
        {busy ? '处理中…' : '确认全部勾选 (' + items.length + ')'}</button>
    </div>}
    {open && <div className="wb-review-list">
      {!filtered.length && <p>{running ? '正在检查目录和媒体信息…' : filter === 'inbox' && rows.length ? '没有待处理的视频，可切换到“样片”或“全部记录”。' : '当前没有匹配的视频。'}</p>}
      {filtered.slice(current * pageSize, (current + 1) * pageSize).map((group, index) => {
        const r = group[0];
        const previous = filtered[current * pageSize + index - 1]?.[0];
        return <article key={r.video.id}>{(!previous || owner(previous) !== owner(r) || index === 0) &&
          <h3>{owner(r)}{r.candidate && ' · 项目未收录'}</h3>}
          {renderRow(r)}
          {group.length > 1 && <details><summary>查看历史版本 ({group.length - 1})</summary>
            {group.slice(1).map(item => renderRow(item, true))}</details>}
        </article>;
      })}
      {filtered.length > pageSize && <div className="wb-row wb-actions">
        <button disabled={!current} onClick={() => setPage(current - 1)}>上一页</button>
        <span>{current + 1} / {Math.ceil(filtered.length / pageSize)} 页</span>
        <button disabled={(current + 1) * pageSize >= filtered.length} onClick={() => setPage(current + 1)}>下一页</button>
      </div>}
      <p>已检查 {review?.scanned || 0} 份视频 · 本次抽帧 {review?.sampled || 0} 份 · 默认仅记录路径，按需归档</p>
    </div>}
  </section>;
}
