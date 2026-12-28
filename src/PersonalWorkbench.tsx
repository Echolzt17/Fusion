import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { RecordSelector } from './RecordSelector';
import { Categories } from './workbench/forms';
import { Dashboard, ExportPanel, FolderIcon, MonthPicker, ProjectCard, ScanBar, TypeOverview } from './workbench/views';
import { Editor, type Panel } from './workbench/editor';
import { VideoReview } from './workbench/VideoReview';
import { LocalFiles } from './workbench/LocalFiles';
import {
  duration, final, isVideoPath, sumDuration, todayMonth,
  type ArchiveKind, type Change, type Edit, type Project, type Rework, type ScanAction, type Snapshot, type Status,
} from './workbench/types';
import './workbench/workbench.css';

const readError = (error: unknown) => String(error).replace(/^Error: /, '');
const internalDrop = 'application/x-fusion-workbench-project';
const scanActive = (scan: Status['scan'] | undefined) => !!scan && ['running', 'pausing', 'stopping'].includes(scan.phase);

export function PersonalWorkbench({ disabled, onReady }: { disabled: boolean; onReady?: () => void }) {
  const [view, setView] = useState<'projects' | 'files'>('projects');
  const [month, setMonth] = useState(todayMonth);
  const [annual, setAnnual] = useState(false);
  const [data, setData] = useState<Snapshot>();
  const [drafts, setDrafts] = useState<Record<string, number>>({});
  const [status, setStatus] = useState<Status>();
  const [panel, setPanel] = useState<Panel>();
  const [detail, setDetail] = useState<Project>();
  const [category, setCategory] = useState('');
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('all');
  const [sort, setSort] = useState('date');
  const [list, setList] = useState(false);
  const [selection, setSelection] = useState(false);
  const [selected, setSelected] = useState<string[]>([]);
  const [batchType, setBatchType] = useState('other');
  const [rememberType, setRememberType] = useState(false);
  const [oneTimePath, setOneTimePath] = useState<string>();
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const root = useRef<HTMLDivElement>(null);
  const monthRef = useRef(month);
  const revision = useRef<number | undefined>(undefined);
  const request = useRef(0);
  const detailRequest = useRef(0);
  const inOperation = useRef(false);
  const disabledRef = useRef(disabled);
  disabledRef.current = disabled;

  async function load(period = monthRef.current) {
    const id = ++request.current;
    const next = await invoke<Snapshot>('workbench_snapshot', { month: period });
    if (id !== request.current || period !== monthRef.current) return;
    revision.current = next.revision;
    setData(next);
  }

  async function refreshStatus() {
    const next = await invoke<Status>('workbench_status');
    setStatus(next);
    if (revision.current !== next.revision) await load();
    return next;
  }

  useEffect(() => {
    void refreshStatus().catch(cause => setError(readError(cause)));
    return () => { request.current++; detailRequest.current++; };
  }, []);

  const becameReady = data !== undefined;
  useEffect(() => {
    if (becameReady) onReady?.();
  }, [becameReady, onReady]);

  const working = scanActive(status?.scan) || status?.export?.phase === 'running';
  useEffect(() => {
    if (!working) return;
    let active = true;
    let running = false;
    const timer = window.setInterval(() => {
      if (running) return;
      running = true;
      void refreshStatus().catch(cause => { if (active) setError(readError(cause)); }).finally(() => { running = false; });
    }, 900);
    return () => { active = false; window.clearInterval(timer); };
  }, [working]);

  function changeMonth(period: string) {
    if (period === monthRef.current) return;
    monthRef.current = period;
    setMonth(period);
    setSelected([]);
    setNotice('');
    setError('');
    void load(period).catch(cause => setError(readError(cause)));
  }

  function changePanel(next?: Panel) {
    setError('');
    setNotice('');
    setPanel(next);
    const id = ++detailRequest.current;
    if (next?.kind === 'project') {
      setDetail(data?.projects.find(project => project.id === next.id));
      void invoke<Project>('workbench_project', { id: next.id }).then(project => {
        if (id === detailRequest.current) setDetail(project);
      }).catch(cause => { if (id === detailRequest.current) setError(readError(cause)); });
    }
  }

  async function perform<T>(label: string, task: () => Promise<T>, refresh = true): Promise<T | undefined> {
    if (disabledRef.current || inOperation.current) return undefined;
    inOperation.current = true;
    setBusy(label);
    setError('');
    setNotice('');
    try {
      const result = await task();
      if (refresh) await refreshStatus();
      return result;
    } catch (cause) {
      setError(readError(cause));
      return undefined;
    } finally {
      inOperation.current = false;
      setBusy('');
    }
  }

  const save = async (edit: Edit) => {
    const result = await perform('正在保存', () => invoke<string | null>('workbench_edit', { edit }));
    if (edit.type === 'removeProject' && result !== undefined) {
      setSelected(current => current.filter(id => id !== edit.id));
      setDetail(current => current?.id === edit.id ? undefined : current);
    }
    return result;
  };
  const choose = async (kind: 'scan' | 'outputs' | 'project' | 'destination' | 'video') =>
    await perform('请选择文件或目录', () => invoke<string[]>('workbench_pick', { kind }), false) ?? [];
  const scan = (action: ScanAction) => { void perform('正在切换扫描状态', () => invoke('workbench_scan', { action })); };
  const open = (kind: 'project' | 'video' | 'export', id: string) => {
    void perform('正在打开', () => invoke('workbench_open', { kind, id }), false);
  };

  async function attach(projectId: string, paths: string[], workId: string | null = null) {
    if (!paths.length) return;
    const count = await perform('正在读取样片', () => invoke<number>('workbench_add_videos', { attachments: [{ projectId, paths, workId }] }));
    if (count === undefined) return;
    setNotice(count ? `已添加 ${count} 个样片文件` : '相同样片已在项目中，条数保持不变');
    const id = detailRequest.current;
    const next = await invoke<Project>('workbench_project', { id: projectId }).catch(() => undefined);
    if (next && id === detailRequest.current) setDetail(current => current?.id === projectId ? next : current);
  }

  async function pickSamples(projectId: string, workId: string | null = null) {
    await attach(projectId, await choose('video'), workId);
  }

  const dropHandler = useRef<(paths: string[], x: number, y: number) => void>(() => {});
  dropHandler.current = (paths, x, y) => {
    if (disabledRef.current || inOperation.current || (panel && panel.kind !== 'project')) return;
    const element = document.elementFromPoint(x / (window.devicePixelRatio || 1), y / (window.devicePixelRatio || 1));
    if (!element || !(root.current?.contains(element) || element.closest('.wb-sheet'))) return;
    const videos = paths.filter(isVideoPath);
    if (!videos.length) { setError('请拖入视频文件。项目文件夹可通过「添加项目」关联。'); return; }
    const target = element.closest<HTMLElement>('[data-wb-project]');
    if (target?.dataset.wbProject) void attach(target.dataset.wbProject, videos, target.dataset.wbWork ?? null);
    else changePanel({ kind: 'assign', paths: videos });
  };
  useEffect(() => {
    let active = true;
    let stop: (() => void) | undefined;
    void (async () => {
      try {
        stop = await getCurrentWebview().onDragDropEvent(event => {
          if (active && event.payload.type === 'drop') dropHandler.current(event.payload.paths, event.payload.position.x, event.payload.position.y);
        });
        if (!active) stop();
      } catch { /* Browser preview uses the picker fallback. */ }
    })();
    return () => { active = false; stop?.(); };
  }, []);

  async function startExport(kind: ArchiveKind) {
    const period = monthRef.current;
    let destination = oneTimePath || data?.destination;
    const remember = !destination;
    if (!destination) [destination] = await choose('destination');
    if (!destination) return;
    const result = await perform('正在准备导出', async () => {
      await invoke('workbench_export', { kind, month: period, destination, remember });
      return true;
    });
    if (result) setOneTimePath(undefined);
  }

  async function openRework(projectId: string, change?: Change, record?: Rework) {
    const project = await perform('正在读取项目', () => invoke<Project>('workbench_project', { id: projectId }), false);
    if (project) changePanel({ kind: 'rework', project, change, record });
  }

  async function assign(groups: Map<string, string[]>) {
    const attachments = Array.from(groups, ([projectId, paths]) => ({ projectId, paths, workId: null }));
    const added = await perform('正在读取样片', () => invoke<number>('workbench_add_videos', { attachments }));
    if (added !== undefined) { changePanel(); setNotice(`已添加 ${added} 个样片文件`); }
  }

  const updateProject = (id: string) => changePanel({ kind: 'project', id });
  const busyOrDisabled = !!busy || disabled;
  const ready = data?.month === month;
  const projects = (ready ? data.projects : []).slice().sort((a, b) => {
    if (sort === 'name') return a.name.localeCompare(b.name, 'zh-CN');
    const aw = a.works.filter(w => (w.monthOverride ?? a.month) === month);
    const bw = b.works.filter(w => (w.monthOverride ?? b.month) === month);
    if (sort === 'works') return bw.length - aw.length;
    if (sort === 'duration') return (sumDuration(bw) ?? -1) - (sumDuration(aw) ?? -1);
    return (b.created ?? '').localeCompare(a.created ?? '') || a.name.localeCompare(b.name, 'zh-CN');
  });
  const hasSamples = (p: Project) => !!drafts[p.id] || p.works.some(work => (work.monthOverride ?? p.month) === month && final(work));
  const listed = projects.filter(p => p.month === month || p.works.some(work => (work.monthOverride ?? p.month) === month));
  const withVideo = listed.filter(hasSamples).length;
  const visible = listed.filter(p =>
    (!category || p.categoryId === category) &&
    (filter === 'all' || hasSamples(p) === (filter === 'with')) &&
    (!query.trim() || [p.name, p.details.publication.platform, p.details.publication.accountName, ...p.origins.map(o => o.path),
      ...p.works.flatMap(w => [w.name, ...w.videos.map(video => video.name)])]
      .some(value => value.toLowerCase().includes(query.trim().toLowerCase())))
  );

  function confirm(label: string, body: string, edit: Edit, next?: () => void) {
    changePanel({ kind: 'confirm', label, body, run: async () => {
      if (await save(edit) !== undefined) { if (next) next(); else changePanel(); }
    } });
  }

  return <div className="wb" ref={root}>
    <nav className="wb-row wb-segment wb-view-switch" aria-label="工作台视图">
      <button aria-pressed={view === 'projects'} onClick={() => { setView('projects'); changePanel(); }}>项目月报</button>
      <button aria-pressed={view === 'files'} onClick={() => { setView('files'); changePanel(); }}>本地文件</button>
    </nav>
    {view === 'projects' && <MonthPicker month={month} current={todayMonth()} onChange={changeMonth} annual={annual} onAnnual={setAnnual} />}
    {!panel && busy && <div className="wb-message" role="status">{busy}…</div>}
    {!panel && notice && <div className="wb-message" role="status">{notice}</div>}
    {!panel && error && <div className="wb-message wb-error" role="alert">{error}{!data && <button onClick={() => void perform('正在重试', refreshStatus, false)}>重试</button>}</div>}
    {view === 'files' && <LocalFiles disabled={busyOrDisabled} onSamples={data ? paths => changePanel({ kind: 'assign', paths }) : undefined} />}
    {view === 'projects' && !ready && !error && <section className="wb-panel" role="status">正在加载工作台…</section>}
    {view === 'projects' && ready &&
      <ScanBar data={data} status={status?.scan} action={scan} configure={() => changePanel({ kind: 'scope' })} busy={busyOrDisabled} />}
    {data && <VideoReview visible={view === 'projects' && ready && !annual} disabled={busyOrDisabled}
      revision={data.revision} projects={data.projectIndex} choose={() => choose('outputs')} refresh={refreshStatus} updateDrafts={setDrafts} />}
    {view === 'projects' && ready && <>
      <Dashboard data={data} annual={annual} onMonth={period => { changeMonth(period); setAnnual(false); }} />
      {!annual && <>
        <div className="wb-overview">
          <TypeOverview data={data} selected={category} onSelect={setCategory} edit={() => changePanel({ kind: 'categories' })} />
          <section className="wb-panel wb-findings">
            <div className="wb-row wb-space"><h2>扫描发现</h2><button onClick={() => changePanel({ kind: 'findings' })}>查看发现</button></div>
            <div className="wb-findings-cell"><strong>{data.candidates.length}</strong><span>个可能的项目</span></div>
            <div className="wb-findings-cell"><strong>{data.changes.length}</strong><span>个历史项目有新改动</span></div>
          </section>
        </div>
        <section className="wb-projects" aria-labelledby="wb-projects-title">
          <div className="wb-row wb-space wb-project-heading"><h2 id="wb-projects-title">本月项目</h2>
            <button className="primary" onClick={() => changePanel({ kind: 'projectEdit' })}>＋ 添加项目</button></div>
          <div className="wb-segment wb-filters" aria-label="样片筛选">
            {([['all', `全部 ${listed.length}`], ['with', `已添加样片 ${withVideo}`], ['without', `尚未添加样片 ${listed.length - withVideo}`]] as const).map(([id, label]) =>
              <button key={id} aria-pressed={filter === id} onClick={() => setFilter(id)}>{label}</button>)}
          </div>
          <div className="wb-project-toolbar">
            <input type="search" value={query} onChange={event => setQuery(event.target.value)} placeholder="筛选本月项目、作品或样片…" aria-label="搜索项目或作品" />
            <RecordSelector compact closeOnSelect align="start" label="筛选工作类型" value={category} onChange={setCategory}
              options={[{ value: '', label: '全部类型' }, ...data.categories.map(c => ({ value: c.id, label: c.name }))]} />
            <RecordSelector compact closeOnSelect align="start" label="项目排序" value={sort} onChange={setSort} options={[
              { value: 'date', label: '创建日期' }, { value: 'name', label: '项目名称' },
              { value: 'works', label: '作品数量' }, { value: 'duration', label: '时长' },
            ]} />
            <div className="wb-segment wb-view" aria-label="项目视图">
              <button aria-pressed={!list} onClick={() => setList(false)}>卡片</button><button aria-pressed={list} onClick={() => setList(true)}>列表</button>
            </div>
            <button aria-pressed={selection} onClick={() => { setSelection(!selection); setSelected([]); }}>批量归类</button>
          </div>
          {selection && <div className="wb-row wb-batch">
            <span>已选 {selected.length} 项</span><button onClick={() => setSelected(visible.map(p => p.id))}>选中筛选结果</button>
            <Categories categories={data.categories} value={batchType} onChange={setBatchType} label="移动到" />
            <label className="wb-row"><input type="checkbox" checked={rememberType} onChange={event => setRememberType(event.target.checked)} />记住同一上级目录的分类</label>
            <button disabled={!selected.length || busyOrDisabled} onClick={async () => {
              if (await save({ type: 'moveProjects', ids: selected, categoryId: batchType, remember: rememberType }) !== undefined) {
                setSelected([]); setSelection(false); setRememberType(false);
              }
            }}>应用分类</button>
          </div>}
          {!visible.length && <div className="wb-panel wb-empty"><FolderIcon />
            <h3>{data.projectIndex.length ? '没有符合条件的项目' : '开始整理你的工作成果'}</h3>
            <p>{data.projectIndex.length ? '可以切换月份、调整筛选或添加一个项目。' : '点击「识别制作项目」，也可手动添加。'}</p>
          </div>}
          {data.categories.map(group => {
            const items = visible.filter(p => p.categoryId === group.id);
            if (!items.length && !listed.length) return null;
            const total = data.byType.find(item => item.id === group.id)?.totals;
            return <details className="wb-group" key={group.id} open
              style={{ '--wb-type': group.color } as CSSProperties}
              onDragOver={event => { if (event.dataTransfer.types.includes(internalDrop)) { event.preventDefault(); event.dataTransfer.dropEffect = 'move'; } }}
              onDrop={event => {
                const project = event.dataTransfer.getData(internalDrop);
                if (!project) return;
                event.preventDefault();
                void save({ type: 'moveProjects', ids: [project], categoryId: group.id, remember: false });
              }}>
              <summary><span className="wb-type-dot" /><strong>{group.name}</strong>
                <span>{total?.projects ?? 0} 项 · {total?.works ?? 0} 条{total?.durationSeconds != null ? ` · ${duration(total.durationSeconds)}` : ''}</span></summary>
              {!!items.length && <div className={list ? 'wb-list' : 'wb-cards'}>
                {items.map(project => <ProjectCard key={project.id} drafts={drafts[project.id]} project={project} month={month} category={group} selection={selection}
                  checked={selected.includes(project.id)} onCheck={() => setSelected(current => current.includes(project.id) ? current.filter(id => id !== project.id) : [...current, project.id])}
                  remove={() => changePanel({ kind: 'deleteProject', project })}
                  open={() => updateProject(project.id)} add={() => void pickSamples(project.id)} play={video => open('video', video.id)} list={list} />)}
              </div>}
            </details>;
          })}
        </section>
        {!!data.reworks.length && <section className="wb-panel wb-reworks"><h2>本月返工</h2>
          {data.reworks.map(record => <div className="wb-row wb-space wb-result" key={record.id}>
            <div><strong>{data.projectIndex.find(p => p.id === record.projectId)?.name}</strong><p>{record.date}{record.notes && ` · ${record.notes}`}</p></div>
            <div className="wb-row wb-actions"><button onClick={() => void openRework(record.projectId, undefined, record)}>编辑</button>
              <button onClick={() => confirm('移除返工记录', '移除后会更新对应月份的返工次数。', { type: 'removeRework', id: record.id })}>移除</button></div>
          </div>)}
        </section>}
      </>}
      {!annual && <ExportPanel data={oneTimePath ? { ...data, destination: oneTimePath } : data} status={status?.export}
        busy={busyOrDisabled} replace={() => changePanel({ kind: 'destination' })} start={kind => void startExport(kind)}
        cancel={() => void perform('正在取消', () => invoke('workbench_cancel_export'))} open={id => open('export', id)} />}
    </>}
    {panel && data && <Editor panel={panel} data={data} month={month} busy={busy} disabled={disabled} error={error} notice={notice}
      detail={detail} oneTimePath={oneTimePath} setOneTimePath={setOneTimePath} changePanel={changePanel} save={save}
      choose={choose} confirm={confirm} pickSamples={pickSamples} open={open} openRework={openRework} assign={assign} />}
  </div>;
}
