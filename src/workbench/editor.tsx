import { useState, type CSSProperties } from 'react';
import { CategoryForm, Categories, ProjectForm, ProjectSelect, ReworkForm, Sheet, WorkForm, type Pick, type Commit } from './forms';
import { RecordSelector } from '../RecordSelector';
import { MonthSelect } from './MonthSelect';
import { Cover, FolderIcon } from './views';
import {
  duration, fileName, final, periodLabel, sizeLabel, workDuration,
  type Candidate, type Category, type Change, type Edit, type Project, type Rework, type Snapshot, type Work,
} from './types';

export type Panel =
  | { kind: 'scope' | 'findings' | 'categories' | 'destination' }
  | { kind: 'project'; id: string }
  | { kind: 'deleteProject'; project: Project; fromDetail?: boolean }
  | { kind: 'projectEdit'; project?: Project }
  | { kind: 'work'; project: Project; work?: Work }
  | { kind: 'combineWorks'; project: Project; work: Work }
  | { kind: 'rework'; project: Project; change?: Change; record?: Rework }
  | { kind: 'category'; category?: Category }
  | { kind: 'candidate'; candidate: Candidate }
  | { kind: 'assign'; paths: string[]; initialProjectId?: string }
  | { kind: 'merge' | 'split'; project: Project }
  | { kind: 'confirm'; label: string; body: string; run: () => Promise<void> };

type Confirm = (label: string, body: string, edit: Edit, next?: () => void) => void;
export function Editor({
  panel, data, month, busy, disabled, error, notice, detail, oneTimePath, setOneTimePath,
  changePanel, save, choose, confirm, pickSamples, open, openRework, assign,
}: {
  panel: Panel; data: Snapshot; month: string; busy: string; disabled: boolean; error: string; notice: string;
  detail?: Project; oneTimePath?: string; setOneTimePath: (path?: string) => void;
  changePanel: (panel?: Panel) => void; save: Commit; choose: Pick; confirm: Confirm;
  pickSamples: (projectId: string, workId?: string) => Promise<void>; open: (kind: 'project' | 'video', id: string) => void;
  openRework: (projectId: string, change?: Change) => Promise<void>; assign: (groups: Map<string, string[]>) => Promise<void>;
}) {
  const close = () => {
    if (busy) return;
    if (panel.kind === 'deleteProject' && panel.fromDetail) changePanel({ kind: 'project', id: panel.project.id });
    else changePanel();
  };
  const updateProject = (id: string) => changePanel({ kind: 'project', id });
  let title = '个人工作台';
  let content;
  let subtitle: string | undefined;
  switch (panel.kind) {
    case 'scope':
      title = '扫描范围';
      subtitle = '范围会用于下一次手动扫描。';
      content = <ScopeForm roots={data.roots} choose={choose} save={save} close={close} />;
      break;
    case 'findings':
      title = '扫描发现';
      subtitle = periodLabel(month);
      content = <>
        <h3>可能的项目 · {data.candidates.length}</h3>
        {data.candidates.length ? data.candidates.map(candidate => <div className="wb-row wb-space wb-result" key={candidate.id}>
          <div><strong>{candidate.name}</strong><p>{candidate.conflict ? '可能与已有项目重复 · ' : ''}{candidate.evidence}</p><small title={candidate.origin.path}>{candidate.origin.path}</small></div>
          <button onClick={() => changePanel({ kind: 'candidate', candidate })}>核对</button>
        </div>) : <p className="wb-muted">这个月没有待确认的扫描候选。</p>}
        <h3>旧项目有新改动 · {data.changes.length}</h3>
        {data.changes.length ? data.changes.map(change => <div className="wb-row wb-space wb-result" key={change.id}>
          <div><strong>{data.projectIndex.find(p => p.id === change.projectId)?.name}</strong><p>{change.date}</p></div>
          <div className="wb-row wb-actions"><button onClick={() => void openRework(change.projectId, change)}>记为返工</button>
            <button onClick={() => void save({ type: 'dismissChange', id: change.id })}>忽略改动</button></div>
        </div>) : <p className="wb-muted">这个月没有待核对的跨月改动。</p>}
      </>;
      break;
    case 'candidate':
      title = '核对项目归属';
      subtitle = panel.candidate.name;
      content = <CandidateForm candidate={panel.candidate} data={data} month={month} save={save} done={() => changePanel({ kind: 'findings' })} />;
      break;
    case 'categories':
      title = '管理分类';
      content = <><div className="wb-row wb-space"><p>分类顺序同时用于工作台和导出文件夹。</p>
        <button onClick={() => changePanel({ kind: 'category' })}>新增分类</button></div>
      {data.categories.map(c => <div key={c.id} className="wb-row wb-space wb-result">
        <span className="wb-row" style={{ '--wb-type': c.color } as CSSProperties}><i className="wb-type-dot" />{c.name}</span>
        <button onClick={() => changePanel({ kind: 'category', category: c })}>编辑</button>
      </div>)}</>;
      break;
    case 'category':
      title = panel.category ? '编辑分类' : '新增分类';
      content = <CategoryForm key={panel.category?.id ?? 'new'} categories={data.categories} category={panel.category} save={save} saved={() => changePanel({ kind: 'categories' })} />;
      break;
    case 'destination':
      title = '选择保存位置';
      content = <div className="wb-fields">
        <p>默认位置 · {data.destination ?? '尚未选择'}</p>
        {oneTimePath && <p>本次位置 · {oneTimePath}</p>}
        <button onClick={async () => {
          const [path] = await choose('destination');
          if (path) { setOneTimePath(path); changePanel(); }
        }}>仅本次更换</button>
        <button className="primary" onClick={async () => {
          const [path] = await choose('destination');
          if (path && await save({ type: 'setDestination', path }) !== undefined) { setOneTimePath(undefined); changePanel(); }
        }}>选择并设为默认</button>
      </div>;
      break;
    case 'deleteProject': {
      const { project } = panel;
      title = '删除项目';
      content = <div className="wb-fields wb-delete-confirm">
        <strong>确定从工作台删除「{project.name}」吗？</strong>
        {project.origins.length > 0 && <small>{project.origins.map(o => o.path).join(' · ')}</small>}
        <p>将删除该项目在所有月份的记录，包括 {project.works.length} 条作品和关联的返工记录。月报会同步更新，删除后无法撤销。</p>
        <p>本地项目文件夹、视频原件和已导出的归档都会保留。{project.origins.length > 0 && '重新扫描会忽略已删除的项目位置。'}</p>
        <div className="wb-form-actions">
          <button type="button" onClick={close}>取消</button>
          <button type="button" className="wb-confirm-delete" onClick={async () => {
            if (await save({ type: 'removeProject', id: project.id }) !== undefined) changePanel();
          }}>确认删除</button>
        </div>
      </div>;
      break;
    }
    case 'projectEdit':
      title = panel.project ? '编辑项目' : '添加项目';
      content = <ProjectForm project={panel.project} month={month} categories={data.categories} contacts={data.contacts} choose={choose} save={save}
        saved={id => { if (id) updateProject(id); }} />;
      break;
    case 'project': {
      const project = detail?.id === panel.id ? detail : undefined;
      title = project?.name ?? '项目详情';
      subtitle = project ? [data.categories.find(c => c.id === project.categoryId)?.name, project.month].filter(Boolean).join(' · ') : undefined;
      content = project ? <ProjectDetail project={project} busy={!!busy || disabled} add={workId => void pickSamples(project.id, workId)}
        open={open} changePanel={changePanel} confirm={confirm}
        update={async edit => { if (await save(edit) !== undefined) updateProject(project.id); }} /> : !error ? <p role="status">正在读取项目…</p> : null;
      break;
    }
    case 'work':
      title = panel.work ? '编辑作品' : '手动添加作品';
      subtitle = panel.project.name;
      content = <WorkForm project={panel.project} work={panel.work} contacts={data.contacts} save={save} saved={() => updateProject(panel.project.id)} />;
      break;
    case 'combineWorks':
      title = '合并为同一作品';
      subtitle = panel.work.name;
      content = <CombineWorksForm project={panel.project} work={panel.work} save={save} done={() => updateProject(panel.project.id)} />;
      break;
    case 'rework':
      title = panel.record ? '编辑返工' : '记录返工';
      subtitle = panel.project.name;
      content = <ReworkForm project={panel.project} change={panel.change} record={panel.record} month={month} save={save} saved={() => changePanel()} />;
      break;
    case 'merge':
    case 'split':
      title = panel.kind === 'merge' ? '合并到已有项目' : '拆出为独立项目';
      subtitle = panel.project.name;
      content = <ProjectMoveForm kind={panel.kind} project={panel.project} all={data.projectIndex} save={save} done={updateProject} />;
      break;
    case 'assign':
      if (!data.projectIndex.length) {
        title = '新建项目并继续分配';
        subtitle = '保存项目后可核对样片归属，原文件不会移动。';
        const parents = new Set(panel.paths.map(path => path.replace(/[\\/][^\\/]+$/, '')));
        const suggested = panel.paths.length === 1 ? fileName(panel.paths[0]).replace(/\.[^.]+$/, '')
          : parents.size === 1 ? fileName([...parents][0]) : '';
        content = <ProjectForm suggestedName={suggested.slice(0, 160)} month={month} categories={data.categories} contacts={data.contacts}
          choose={choose} save={save} saved={id => changePanel({ ...panel, initialProjectId: id })} />;
      } else {
        title = '分配样片';
        content = <AssignForm paths={panel.paths} data={data} assign={assign} initialProjectId={panel.initialProjectId} />;
      }
      break;
    case 'confirm':
      title = panel.label;
      content = <><p>{panel.body}</p><div className="wb-form-actions"><button onClick={close}>取消</button>
        <button className="primary" onClick={() => void panel.run()}>确认</button></div></>;
      break;
  }
  return <Sheet key={panel.kind} title={title} subtitle={subtitle} drawer={panel.kind === 'project' || panel.kind === 'projectEdit'}
    busy={!!busy} close={close}>
    {busy && <p className="wb-message" role="status">{busy}…</p>}
    {error && <p className="wb-error" role="alert">{error}</p>}
    {notice && <p className="wb-message" role="status">{notice}</p>}
    <fieldset disabled={!!busy || disabled} className="wb-fieldset">{content}</fieldset>
  </Sheet>;
}

function ScopeForm({ roots, choose, save, close }: { roots: string[]; choose: Pick; save: Commit; close: () => void }) {
  const [paths, setPaths] = useState(roots);
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    if (await save({ type: 'setRoots', paths }) !== undefined) close();
  }}>
    <p>{paths.length ? '下一次仅扫描列表中的目录。' : '全部本地磁盘 · 包括已连接的固定盘和移动盘。'}</p>
    {paths.map(path => <div className="wb-row wb-space wb-result" key={path}>
      <span className="wb-path" title={path}>{path}</span><button type="button" onClick={() => setPaths(list => list.filter(value => value !== path))}>移除</button></div>)}
    <div className="wb-row wb-actions">
      <button type="button" onClick={async () => setPaths([...new Set([...paths, ...await choose('scan')])])}>添加盘符或文件夹</button>
      {paths.length > 0 && <button type="button" onClick={() => setPaths([])}>使用全部本地磁盘</button>}
    </div>
    <div className="wb-form-actions"><button className="primary" type="submit">保存范围</button></div>
  </form>;
}

function CandidateForm({ candidate, data, month, save, done }: {
  candidate: Candidate; data: Snapshot; month: string; save: Commit; done: () => void;
}) {
  const [category, setCategory] = useState(candidate.categoryId);
  const [period, setPeriod] = useState(candidate.created?.slice(0, 7) ?? month);
  const [project, setProject] = useState('');
  return <div className="wb-fields">
    <p>{candidate.evidence}</p><small className="wb-path" title={candidate.origin.path}>{candidate.origin.path}</small>
    <Categories categories={data.categories} value={category} onChange={setCategory} />
    <div className="wb-field"><span>统计月份</span><MonthSelect value={period} onChange={setPeriod} /></div>
    <button className="primary" disabled={!period} onClick={async () => {
      if (await save({ type: 'resolveCandidate', id: candidate.id, choice: 'accept', categoryId: category, period }) !== undefined) done();
    }}>收录为项目</button>
    {!!data.projectIndex.length && <div className="wb-field-grid">
      <ProjectSelect projects={data.projectIndex} value={project} onChange={setProject} />
      <button disabled={!project} onClick={async () => {
        if (await save({ type: 'resolveCandidate', id: candidate.id, choice: 'attach', projectId: project }) !== undefined) done();
      }}>关联已有项目</button>
    </div>}
    <button onClick={async () => {
      if (await save({ type: 'resolveCandidate', id: candidate.id, choice: 'ignore' }) !== undefined) done();
    }}>忽略此位置</button>
  </div>;
}

function ProjectDetail({ project, busy, add, open, changePanel, confirm, update }: {
  project: Project; busy: boolean; add: (workId?: string) => void;
  open: (kind: 'project' | 'video', id: string) => void; changePanel: (next?: Panel) => void;
  confirm: Confirm; update: (edit: Edit) => Promise<void>;
}) {
  const back = () => changePanel({ kind: 'project', id: project.id });
  return <div className="wb-fields" data-wb-project={project.id}>
    <div className="wb-row wb-space wb-path-field">
      <span title={project.origins[0]?.path}>{project.origins[0]?.path ?? '本机手动记录'}</span>
      {project.origins.length > 0 && <button onClick={() => open('project', project.id)}>打开文件夹</button>}
    </div>
    <div className="wb-row wb-actions">
      <button onClick={() => changePanel({ kind: 'projectEdit', project })}>编辑项目</button>
      <button onClick={() => changePanel({ kind: 'rework', project })}>记录返工</button>
      <button className="wb-delete-project" onClick={() => changePanel({ kind: 'deleteProject', project, fromDetail: true })}>删除项目</button>
    </div>
    <div className="wb-project-facts">
      {project.created && <span>创建于 {project.created}</span>}
      {project.details.publication.platform && <span>{project.details.publication.platform} {project.details.publication.accountName}</span>}
      {project.details.credits.map((credit, i) => <span key={i}>{credit.role} · {credit.person}</span>)}
    </div>
    <div className="wb-row wb-space"><h3>作品与样片</h3><button onClick={() => changePanel({ kind: 'work', project })}>手动记作品</button></div>
    <button className="wb-drop-zone" onClick={() => add()} disabled={busy}>
      <FolderIcon small />{project.works.some(final) ? '拖入或选择更多样片' : '尚未添加样片 · 拖入或选择视频'}
    </button>
    {project.works.map(work => <article className="wb-work" key={work.id} data-wb-project={project.id} data-wb-work={work.id}>
      <div className="wb-work-head">
        <Cover video={final(work)} />
        <div><strong>{work.name}</strong><p>{workDuration(work) != null ? duration(workDuration(work)) : '时长未记录'}
          {work.monthOverride ? ` · ${work.monthOverride}` : ''}</p></div>
        <button onClick={() => changePanel({ kind: 'work', project, work })}>编辑</button>
      </div>
      {work.videos.map(video => <div key={video.id} className="wb-result wb-version">
        <div className="wb-row wb-space"><div><strong>{video.name}</strong>
          <p>{sizeLabel(video.size)}{video.width && video.height ? ` · ${video.width}×${video.height}` : ''}{video.id === work.finalVideoId ? ' · 交付版本' : ''}</p></div>
          <button onClick={() => open('video', video.id)}>播放</button></div>
        <div className="wb-row wb-actions">
          {video.id !== work.finalVideoId && <button onClick={() => void update({ type: 'setFinalVideo', projectId: project.id, workId: work.id, videoId: video.id })}>设为交付版本</button>}
          <button onClick={() => void update({ type: 'removeVideo', projectId: project.id, workId: work.id, videoId: video.id })}>移除样片关联</button>
        </div>
      </div>)}
      <div className="wb-row wb-actions wb-work-actions">
        <button onClick={() => add(work.id)}>添加这个作品的版本</button>
        {work.videos.length > 0 && project.works.length > 1
          && <button onClick={() => changePanel({ kind: 'combineWorks', project, work })}>合并为另一作品的版本</button>}
        <button onClick={() => confirm('移除作品记录', `移除「${work.name}」的工作台记录，视频原件继续保留。`,
          { type: 'removeWork', projectId: project.id, workId: work.id }, back)}>移除作品</button>
      </div>
    </article>)}
    <details className="wb-history"><summary>整理项目记录</summary>
      <div className="wb-row wb-actions">
        <button onClick={() => changePanel({ kind: 'merge', project })}>合并项目</button>
        {!!project.works.length && <button onClick={() => changePanel({ kind: 'split', project })}>拆分项目</button>}
      </div>
    </details>
  </div>;
}

function ProjectMoveForm({ kind, project, all, save, done }: {
  kind: 'merge' | 'split'; project: Project; all: Snapshot['projectIndex']; save: Commit; done: (id: string) => void;
}) {
  const [target, setTarget] = useState('');
  const [name, setName] = useState('');
  const [selected, setSelected] = useState<string[]>([]);
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    const id = await save(kind === 'merge' ? { type: 'mergeProject', fromId: project.id, toId: target }
      : { type: 'splitProject', id: project.id, name, workIds: selected });
    if (id) done(id);
  }}>
    {kind === 'merge'
      ? <><p>保留目标项目的分类与归属月份，合并作品、目录与返工记录。</p>
        <ProjectSelect projects={all.filter(item => item.id !== project.id)} value={target} onChange={setTarget} label="目标项目" /></>
      : <><label className="wb-field"><span>新项目名称</span><input required value={name} maxLength={160} onChange={event => setName(event.target.value)} /></label>
        {project.works.map(work => <label className="wb-row" key={work.id}>
          <input type="checkbox" checked={selected.includes(work.id)} onChange={e => setSelected(e.target.checked ? [...selected, work.id] : selected.filter(id => id !== work.id))} />{work.name}
        </label>)}</>}
    <div className="wb-form-actions"><button className="primary" type="submit" disabled={kind === 'merge' ? !target : !selected.length}>{kind === 'merge' ? '合并项目' : '拆出项目'}</button></div>
  </form>;
}

function suggestProjects(paths: string[], projects: Snapshot['projectIndex']) {
  const normalize = (name: string) => name.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '');
  const pathKey = (path: string) => path.replace(/\\/g, '/').replace(/^\/\/\?\//, '').replace(/\/+$/, '').toLowerCase();
  // A shared origin is ambiguous even if only one project happens to match the name.
  const origins = new Map<string, string>();
  const names = projects.map(project => {
    for (const path of project.paths ?? []) {
      const key = pathKey(path);
      origins.set(key, origins.has(key) && origins.get(key) !== project.id ? '' : project.id);
    }
    return { id: project.id, name: normalize(project.name) };
  });
  return paths.map(path => {
    let parent = pathKey(path);
    while (parent.includes('/')) {
      parent = parent.slice(0, parent.lastIndexOf('/'));
      const id = origins.get(parent);
      if (id !== undefined) return { id, reason: id ? '项目目录匹配' : '多个项目共用此目录' };
    }
    const stem = normalize(fileName(path).replace(/\.[^.]+$/, ''));
    const matches = names.filter(project => project.name.length >= 3 && stem.includes(project.name));
    return matches.length === 1 ? { id: matches[0].id, reason: '文件名匹配' }
      : { id: '', reason: matches.length ? '文件名匹配多个项目' : '未匹配' };
  });
}

function AssignForm({ paths, data, assign, initialProjectId }: {
  paths: string[]; data: Snapshot; assign: (groups: Map<string, string[]>) => Promise<void>; initialProjectId?: string;
}) {
  const [suggestions] = useState(() => suggestProjects(paths, data.projectIndex));
  const [targets, setTargets] = useState(() => suggestions.map(item => initialProjectId ?? item.id));
  const count = targets.filter(Boolean).length;
  return <form className="wb-fields" onSubmit={event => {
    event.preventDefault();
    const groups = new Map<string, string[]>();
    for (const [i, path] of paths.entries()) {
      if (targets[i]) groups.set(targets[i], [...(groups.get(targets[i]) ?? []), path]);
    }
    if (groups.size) void assign(groups);
  }}>
    <p>优先匹配项目目录，其次匹配文件名。只保存已选择项目的样片。</p>
    {paths.length > 1 && count < paths.length && <ProjectSelect label="将剩余样片统一分配到" projects={data.projectIndex} value="" optional
      onChange={value => setTargets(previous => previous.map(target => target || value))} />}
    <div className="wb-row wb-space">
      <span>已选 {count} / {paths.length} 条</span>
      <div className="wb-row wb-actions">
        {paths.length > 1 && <button type="button" onClick={() => setTargets(suggestions.map(item => item.id))}>恢复匹配</button>}
        <button className="primary" type="submit" disabled={!count}>保存样片归属</button>
      </div>
    </div>
    {paths.map((path, index) => <div className="wb-assignment" key={`${path}-${index}`}>
      <ProjectSelect optional label={fileName(path)} projects={data.projectIndex} value={targets[index]}
        onChange={value => setTargets(previous => previous.map((target, i) => i === index ? value : target))} />
      <small title={path}>{targets[index] === suggestions[index].id ? suggestions[index].reason : targets[index] ? '已指定' : '暂不分配'} · {path}</small>
    </div>)}
  </form>;
}

function versionStem(value: string) {
  return value.toLowerCase().replace(/(?:[ _.-]+(?:v|ver|version)\d+|[（(](?:初版|终版|最终版|修改版)[）)]|[ _.-]+(?:初版|终版|最终版|修改版))$/i, '').trim();
}

function CombineWorksForm({ project, work, save, done }: { project: Project; work: Work; save: Commit; done: () => void }) {
  const others = project.works.filter(item => item.id !== work.id);
  const sameName = others.filter(item => versionStem(item.name) === versionStem(work.name));
  const [target, setTarget] = useState(sameName.length === 1 ? sameName[0].id : '');
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    if (await save({ type: 'combineWorks', projectId: project.id, fromId: work.id, toId: target })) done();
  }}>
    <p>确认后，样片合并进目标作品的版本列表，沿用目标的统计月份和交付版本。</p>
    <div className="wb-field"><span>目标作品</span>
      <RecordSelector compact closeOnSelect required align="start" label="目标作品" value={target} onChange={setTarget}
        options={[{ value: '', label: '选择作品' }, ...others.map(item => ({ value: item.id, label: item.name }))]} />
    </div>
    <div className="wb-form-actions"><button type="submit" className="primary" disabled={!target}>确认合并</button></div>
  </form>;
}
