import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { RecordSelector } from '../RecordSelector';
import { Sheet } from './forms';
import { dateTime, isVideoPath, sizeLabel } from './types';
import './local-files.css';

type Status = {
  roots: string[]; phase: 'idle' | 'running' | 'pausing' | 'paused' | 'ready' | 'failed';
  generation: number | null; count: number; staged: number; checked: number;
  errors: number; skipped: number; unavailable: number; currentRoot: string;
  lastScan: number | null; error: string | null;
  automatic: boolean; resumeOnOpen: boolean; watching: boolean; revision: number; lastChange: number | null; warning: string | null;
};
type Action = { type: 'pause' | 'resume' | 'clear' | 'disableAuto' } |
  { type: 'start'; roots?: string[]; automatic?: boolean };
type Match = { path: string; name: string; extension: string; folder: boolean; size: number; modified: number | null };
type Page = { generation: number | null; total: number; page: number; pageSize: number; items: Match[] };
const describe = (error: unknown) => String(error).replace(/^Error: /, '');
const number = (value: number) => value.toLocaleString('zh-CN');

const folderScope = (roots: string[]) => roots.length > 0 && roots.every(path => !/^(?:\\\\\?\\)?[A-Za-z]:[\\/]*$/.test(path));

export function LocalFiles({ disabled, onSamples }: { disabled: boolean; onSamples?: (paths: string[]) => void }) {
  const [status, setStatus] = useState<Status>();
  const [query, setQuery] = useState({ text: '', matchPath: false, extension: '', kind: 'all', sort: 'name', page: 0 });
  const [display, setDisplay] = useState<{ key: string; data?: Page; error?: string }>();
  const [error, setError] = useState('');
  const [statusError, setStatusError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [scope, setScope] = useState<string[]>();
  const [confirmClear, setConfirmClear] = useState(false);
  const readingStatus = useRef(0);
  const inAction = useRef(false);
  const queryQueue = useRef<Promise<void>>(Promise.resolve());
  const currentSearch = useRef('');

  async function refreshStatus(activate = false) {
    const id = ++readingStatus.current;
    try {
      let next = await invoke<Status>('workbench_files_status');
      if (readingStatus.current !== id) return;
      if (activate && next.automatic && (next.phase === 'ready' || next.resumeOnOpen) && !next.watching && !disabled) {
        setStatus(next);
        await invoke('workbench_files_action', { action: { type: 'activate' } });
        next = await invoke<Status>('workbench_files_status');
        if (readingStatus.current !== id) return;
      }
      setStatus(current => JSON.stringify(current) === JSON.stringify(next) ? current : next);
      setStatusError('');
    } catch (cause) {
      if (readingStatus.current === id) setStatusError(describe(cause));
    }
  }

  useEffect(() => {
    void refreshStatus(true);
    return () => { readingStatus.current++; };
  }, []);

  const phase = status?.phase;
  const indexing = phase === 'running' || phase === 'pausing';
  useEffect(() => {
    if (!indexing && !status?.watching) return;
    let pending = false;
    const timer = window.setInterval(async () => {
      if (pending || inAction.current) return;
      pending = true;
      await refreshStatus();
      pending = false;
    }, indexing ? 650 : 1600);
    return () => window.clearInterval(timer);
  }, [indexing, status?.watching]);

  async function perform(task: () => Promise<void>) {
    if (inAction.current || disabled) return;
    inAction.current = true;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      await task();
    } catch (cause) {
      setError(describe(cause));
    } finally {
      setBusy(false);
      inAction.current = false;
    }
  }

  function act(action: Action, done?: () => void) {
    void perform(async () => {
      await invoke('workbench_files_action', { action });
      done?.();
      await refreshStatus();
    });
  }

  function indexFolders(roots: string[]) {
    const sameScope = JSON.stringify(roots) === JSON.stringify(status?.roots);
    const automatic = sameScope && (status?.generation != null || status?.phase === 'paused')
      ? status.automatic : folderScope(roots);
    act({ type: 'start', roots, automatic }, () => {
      closeModal();
      updateQuery({ page: 0 });
    });
  }

  function chooseAndStart() {
    void perform(async () => {
      const roots = await invoke<string[]>('workbench_pick', { kind: 'scan' });
      if (!roots.length) return;
      await invoke('workbench_files_action', { action: { type: 'start', roots, automatic: folderScope(roots) } });
      updateQuery({ page: 0 });
      await refreshStatus();
    });
  }

  const generation = status?.generation;
  const pathInput = /[\\/]/.test(query.text);
  const key = JSON.stringify([generation, query]);
  const result = display?.key === key ? display.data : undefined;
  const searchError = display?.key === key ? display.error : '';
  useEffect(() => {
    currentSearch.current = key;
    return () => { currentSearch.current = ''; };
  }, [key]);
  useEffect(() => {
    if (generation == null) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      queryQueue.current = queryQueue.current.then(async () => {
        if (cancelled) return;
        try {
          const next = await invoke<Page>('workbench_files_search', {
            query: { ...query, matchPath: query.matchPath || pathInput },
          });
          // A busy folder can change faster than a large search completes.
          // Deliver this snapshot while its query is current, then run the queued refresh.
          if (currentSearch.current !== key) return;
          if (next.generation === generation) setDisplay({ key, data: next });
          else await refreshStatus();
        } catch (cause) {
          if (!cancelled) setDisplay({ key, error: describe(cause) });
        }
      });
    }, 130);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [generation, key, query, pathInput, status?.revision]);

  const hasIndex = generation != null;
  const blocked = disabled || busy;
  const canResume = phase === 'paused' || phase === 'failed';
  const pages = result ? Math.ceil(result.total / result.pageSize) : 0;
  const modal = scope !== undefined || confirmClear;
  const indexError = error || statusError || status?.error;
  const videos = result?.items.filter(item => !item.folder && isVideoPath(item.path) && item.extension !== 'ts') ?? [];
  const scopeLabel = status?.roots.length ? (status.roots.length === 1 ? status.roots[0] : status.roots.length + ' 个指定位置') : '全部本地磁盘';

  function updateQuery(change: Partial<typeof query>) {
    setQuery(current => ({ ...current, page: 0, ...change }));
  }
  function closeModal() {
    setScope(undefined);
    setConfirmClear(false);
    setError('');
  }

  return <section className="wb-files" aria-labelledby="wb-files-heading">
    <div className="wb-panel wb-files-index">
      <div className="wb-row wb-space wb-files-header">
        <div className="wb-files-title">
          <h2 id="wb-files-heading">本地文件</h2>
          <p title={scopeLabel}>索引范围 · {status ? scopeLabel : '正在读取'}</p>
        </div>
        <div className="wb-row wb-actions">
          {phase === 'idle' && !status?.roots.length && <button className="primary" disabled={blocked} onClick={chooseAndStart}>选择文件夹并建立索引</button>}
          <button disabled={!status || indexing || blocked} onClick={() => { setError(''); setScope(status?.roots ?? []); }}>调整索引范围</button>
          {!indexing && <button className={canResume || !status?.roots.length || status.watching ? '' : 'primary'} disabled={!status || blocked}
            onClick={() => status && indexFolders(status.roots)}>
            {hasIndex ? '更新索引' : canResume ? '重新建立' : status?.roots.length ? '建立索引' : '索引全部本地磁盘'}
          </button>}
          {canResume && <button className="primary" disabled={blocked} onClick={() => act({ type: 'resume' })}>继续索引</button>}
          {indexing && <button disabled={phase === 'pausing' || blocked} onClick={() => act({ type: 'pause' })}>暂停索引</button>}
          {!indexing && (hasIndex || canResume) && <button disabled={blocked} onClick={() => { setError(''); setConfirmClear(true); }}>清除索引</button>}
          {statusError && <button onClick={() => void refreshStatus()}>重试读取</button>}
        </div>
      </div>
      {status && (hasIndex || indexing || canResume) && <div className="wb-row wb-auto-status">
        <label className="wb-row"><input type="checkbox" checked={status.automatic} disabled={indexing || canResume || blocked}
          onChange={event => act(event.target.checked ? { type: 'start', automatic: true } : { type: 'disableAuto' })} />自动更新</label>
        {status.automatic && <span>{indexing ? '索引完成后开始监听' : status.watching ? '正在监听文件变化' : '监听已暂停'}
          {status.lastChange != null && <> · 最近同步 {dateTime(status.lastChange)}</>}</span>}
      </div>}
      {status && <div className="wb-files-status" role="status">
        {status.lastScan != null && <p>已索引 {number(status.count)} 项 · {dateTime(status.lastScan)}
          {!!status.skipped && <> · 排除 {status.skipped} 项</>}{!!status.unavailable && <> · {status.unavailable} 处读取失败</>}</p>}
        {(indexing || canResume) && <>
          <p>{phase === 'pausing' ? '正在保存进度' : phase === 'paused' ? '索引已暂停' : phase === 'failed' ? '索引未完成' : '正在建立索引'}
            {status.currentRoot && <> · {status.currentRoot}</>} · 已检查 {number(status.checked)} 个目录，找到 {number(status.staged)} 项
            {!!status.errors && <> · {status.errors} 处读取失败</>}</p>
          {indexing && <progress className="wb-progress" aria-label="正在建立文件索引" />}
          {hasIndex && <p>目前显示上一次索引结果。</p>}
        </>}
      </div>}
      {(indexError || status?.warning) && !modal && <p className="wb-error" role="alert">{indexError || status?.warning}</p>}
      {notice && <p role="status">{notice}</p>}
    </div>

    <div className="wb-panel wb-files-results">
      <div className="wb-files-filters">
        <input type="search" aria-label="搜索本地文件" placeholder="文件名、路径或 *.mp4"
          value={query.text} maxLength={2048} onChange={event => updateQuery({ text: event.target.value })} />
        <label className="wb-row wb-files-path" title={pathInput ? '输入路径时自动开启' : undefined}><input type="checkbox" checked={query.matchPath || pathInput} disabled={pathInput}
          onChange={event => updateQuery({ matchPath: event.target.checked })} />匹配完整路径</label>
        <input type="search" aria-label="按扩展名筛选" placeholder="扩展名（如 mp4）" value={query.extension} maxLength={32}
          onChange={event => updateQuery({ extension: event.target.value })} />
        <RecordSelector compact closeOnSelect align="start" label="文件类型" value={query.kind}
          options={[{ value: 'all', label: '全部类型' }, { value: 'files', label: '文件' }, { value: 'folders', label: '文件夹' }]}
          onChange={kind => updateQuery({ kind })} />
        <RecordSelector compact closeOnSelect align="start" label="文件排序" value={query.sort}
          options={[{ value: 'name', label: '按名称' }, { value: 'modified', label: '最近修改' }, { value: 'size', label: '大小从大到小' }]}
          onChange={sort => updateQuery({ sort })} />
      </div>
      {!hasIndex && status && <div className="wb-files-empty">
        <h3>{indexing ? '正在扫描索引范围' : '尚无可搜索的索引'}</h3>
        <p>{indexing ? '本轮扫描结束后即可查看文件。' : '选择文件夹后自动建立索引并跟踪变化。整盘索引可手动开启自动更新。'}</p>
      </div>}
      {searchError && <p className="wb-error" role="alert">{searchError}</p>}
      {hasIndex && !result && !searchError && <p className="wb-files-empty" role="status">正在搜索…</p>}
      {result && (!result.total ? <div className="wb-files-empty"><h3>没有符合条件的文件</h3>
        <p>可以调整关键词、扩展名或索引范围。</p></div> : <>
        <div className="wb-row wb-space wb-files-count">
          <p role="status">找到 {number(result.total)} 项</p>
          {onSamples && videos.length > 1 && <button disabled={blocked}
            onClick={() => onSamples(videos.map(item => item.path))}>批量分配本页视频（{videos.length}）</button>}
        </div>
        <div className="wb-files-list">
          {result.items.map(item => <article className="wb-file" key={item.path}>
            <div className="wb-file-kind" aria-hidden="true">{item.folder ? '目录' : item.extension.slice(0, 6) || '文件'}</div>
            <div className="wb-file-label">
              <strong title={item.name}>{item.name}</strong>
              <span title={item.path}>{item.path}</span>
              <small>{item.folder ? '文件夹' : item.size ? sizeLabel(item.size) : '0 B'}{item.modified != null && <> · {dateTime(item.modified)}</>}</small>
            </div>
            <div className="wb-row wb-actions">
              <button disabled={blocked} aria-label={'定位 ' + item.name} onClick={() => void perform(async () => {
                await invoke('workbench_files_reveal', { generation, path: item.path });
              })}>定位</button>
              <button disabled={blocked} aria-label={'复制路径 ' + item.name} onClick={() => void perform(async () => {
                await navigator.clipboard.writeText(item.path);
                setNotice('路径已复制');
              })}>复制路径</button>
              {!item.folder && onSamples && isVideoPath(item.path) && <button disabled={blocked} onClick={() => onSamples([item.path])}>添加为样片</button>}
            </div>
          </article>)}
        </div>
        {pages > 1 && <div className="wb-files-pagination wb-row" aria-label="文件搜索分页">
          <button disabled={result.page === 0} onClick={() => updateQuery({ page: result.page - 1 })}>上一页</button>
          <span>第 {result.page + 1} / {pages} 页</span>
          <button disabled={result.page + 1 >= pages} onClick={() => updateQuery({ page: result.page + 1 })}>下一页</button>
        </div>}
      </>)}
    </div>

    {scope !== undefined && <Sheet title="文件索引范围" busy={busy} close={closeModal}>
      <div className="wb-fields">
        <p>{scope.length ? '仅索引以下文件夹及其子目录。' : '包括当前可用的本地固定盘和移动盘。'}</p>
        {scope.map(path => <div className="wb-row wb-space wb-result" key={path}>
          <span className="wb-path" title={path}>{path}</span>
          <button disabled={blocked} onClick={() => setScope(current => current?.filter(value => value !== path))}>移除</button>
        </div>)}
        {error && <p className="wb-error" role="alert">{error}</p>}
        <div className="wb-row wb-actions">
          <button disabled={blocked} onClick={() => void perform(async () => {
            const selected = await invoke<string[]>('workbench_pick', { kind: 'scan' });
            setScope(current => current && [...new Set([...current, ...selected])]);
          })}>添加文件夹</button>
          {!!scope.length && <button disabled={blocked} onClick={() => setScope([])}>使用全部本地磁盘</button>}
        </div>
        <div className="wb-form-actions">
          <button className="primary" disabled={blocked} onClick={() => indexFolders(scope)}>
            {scope.length ? '保存并建立索引' : '索引全部本地磁盘'}
          </button>
        </div>
      </div>
    </Sheet>}
    {confirmClear && <Sheet title="清除本地文件索引" busy={busy} close={closeModal}>
      <p>清除后需要重新建立索引。原文件、扫描范围和月报记录会保留。</p>
      {error && <p className="wb-error" role="alert">{error}</p>}
      <div className="wb-form-actions">
        <button disabled={blocked} onClick={closeModal}>取消</button>
        <button className="primary" disabled={blocked} onClick={() => act({ type: 'clear' }, () => { closeModal(); updateQuery({ page: 0 }); })}>清除索引</button>
      </div>
    </Sheet>}
  </section>;
}
