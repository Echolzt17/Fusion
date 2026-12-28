import { useId, useState, type ReactNode } from 'react';
import { Modal } from '../Modal';
import { RecordSelector } from '../RecordSelector';
import { MonthSelect } from './MonthSelect';
import {
  duration, emptyDetails, fileName, final, localDate, sizeLabel,
  type Category, type Change, type Contacts, type Details, type Edit,
  type Project, type ProjectIndex, type Rework, type Work,
} from './types';

export function Sheet({ title, subtitle, busy, close, children, drawer = false }: {
  title: string; subtitle?: string; busy: boolean; close: () => void; children: ReactNode; drawer?: boolean;
}) {
  return <Modal label={title} busy={busy} onClose={close}>
    <div className={`wb-sheet${drawer ? ' wb-drawer' : ''}`}>
      <header><div><h2>{title}</h2>{subtitle && <p>{subtitle}</p>}</div>
        <button className="wb-icon-button" aria-label="关闭" disabled={busy} onClick={close}>×</button>
      </header>
      <div className="wb-sheet-body">{children}</div>
    </div>
  </Modal>;
}

export function Categories({ categories, value, onChange, label = '工作类型' }: {
  categories: Category[]; value: string; onChange: (id: string) => void; label?: string;
}) {
  return <div className="wb-field"><span>{label}</span>
    <RecordSelector compact closeOnSelect align="start" label={label} value={value} onChange={onChange}
      options={categories.map(category => ({ value: category.id, label: category.name }))} />
  </div>;
}

export function ProjectSelect({ projects, value, onChange, label = '关联项目', optional = false }: {
  projects: ProjectIndex[]; value: string; onChange: (id: string) => void; label?: string; optional?: boolean;
}) {
  return <div className="wb-field"><span>{label}</span>
    <RecordSelector compact closeOnSelect required={!optional} align="start" label={label} value={value} onChange={onChange} options={[
      { value: '', label: optional ? '暂不分配' : '选择项目' },
      ...projects.map(project => ({ value: project.id, label: project.month ? `${project.name} · ${project.month}` : project.name })),
    ]} />
  </div>;
}

function DetailFields({ value, onChange, contacts, inherit = false }: {
  value: Details; onChange: (next: Details) => void; contacts: Contacts; inherit?: boolean;
}) {
  const peopleList = useId();
  const rolesList = useId();
  const publication = value.publication;
  const fields = [
    ['platform', '发布平台'], ['account', '账号'], ['accountName', '账号名称'], ['date', '发布时间'],
  ] as const;
  return <div className="wb-fields">
    {!!contacts.publications.length && <div className="wb-field"><span>常用发布账号</span>
      <RecordSelector compact closeOnSelect align="start" label="常用发布账号" value="" options={[
        { value: '', label: '快速填入' },
        ...contacts.publications.map((account, index) => ({
          value: String(index), label: [account.platform, account.accountName, account.account].filter(Boolean).join(' · '),
        })),
      ]} onChange={selection => {
        const account = contacts.publications[Number(selection)];
        if (selection && account) onChange({ ...value, publication: { ...account, date: publication.date } });
      }} />
    </div>}
    <div className="wb-field-grid">{fields.map(([key, label]) =>
      <label className="wb-field" key={key}><span>{label}</span><input
        type={key === 'date' ? 'date' : 'text'} maxLength={100}
        value={publication[key]} onChange={event => onChange({ ...value, publication: { ...publication, [key]: event.target.value } })}
      /></label>)}
    </div>
    <div className="wb-row wb-space"><strong>人员分工</strong>
      <button type="button" onClick={() => onChange({ ...value, credits: [...value.credits, { role: '', person: '' }] })}>添加分工</button>
    </div>
    {inherit && <small>作品的发布信息和分工留空时，月报沿用所属项目资料。</small>}
    <datalist id={peopleList}>{contacts.people.map(person => <option key={person} value={person} />)}</datalist>
    <datalist id={rolesList}>{['策划', '制作', '后期', '执行', '配音'].map(role => <option key={role} value={role} />)}</datalist>
    {value.credits.map((credit, index) => <div className="wb-credit" key={index}>
      <input aria-label={`分工 ${index + 1}`} list={rolesList} placeholder="分工" value={credit.role} maxLength={40}
        onChange={event => onChange({ ...value, credits: value.credits.map((entry, i) => i === index ? { ...entry, role: event.target.value } : entry) })} />
      <input aria-label={`人员 ${index + 1}`} list={peopleList} placeholder="人员" value={credit.person} maxLength={100}
        onChange={event => onChange({ ...value, credits: value.credits.map((entry, i) => i === index ? { ...entry, person: event.target.value } : entry) })} />
      <button type="button" aria-label={`移除分工 ${index + 1}`} onClick={() => onChange({ ...value, credits: value.credits.filter((_, i) => i !== index) })}>×</button>
    </div>)}
    <label className="wb-field"><span>备注</span><textarea rows={3} value={value.notes} maxLength={3000}
      onChange={event => onChange({ ...value, notes: event.target.value })} /></label>
  </div>;
}

export type Pick = (kind: 'scan' | 'project' | 'destination' | 'video') => Promise<string[]>;
export type Commit = (edit: Edit) => Promise<string | null | undefined>;
type KeepResult = { saved: (id?: string) => void };
export function ProjectForm({ project, suggestedName, month, categories, contacts, choose, save, saved }: KeepResult & {
  project?: Project; suggestedName?: string; month: string; categories: Category[]; contacts: Contacts; choose: Pick; save: Commit;
}) {
  const [name, setName] = useState(project?.name ?? suggestedName ?? '');
  const [category, setCategory] = useState(project?.categoryId ?? 'other');
  const [creation, setCreation] = useState(project?.created ?? '');
  const [period, setPeriod] = useState(project?.month ?? month);
  const [path, setPath] = useState<string | null>(null);
  const [details, setDetails] = useState(project?.details ?? emptyDetails());
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    const id = await save({
      type: 'saveProject', id: project?.id ?? null, name, categoryId: category,
      created: creation || null, month: period || null, path, details,
    });
    if (id) saved(id);
  }}>
    <label className="wb-field"><span>项目名称</span><input required maxLength={160} value={name} onChange={event => setName(event.target.value)} autoFocus /></label>
    <Categories categories={categories} value={category} onChange={setCategory} />
    <div className="wb-field-grid">
      <label className="wb-field"><span>创建日期</span><input type="date" value={creation} onChange={event => setCreation(event.target.value)} /></label>
      <div className="wb-field"><span>统计月份</span><MonthSelect value={period} onChange={setPeriod} /></div>
    </div>
    <div className="wb-row wb-space wb-path-field">
      <span title={path ?? project?.origins[0]?.path}>{path ?? project?.origins[0]?.path ?? '可关联一个项目文件夹'}</span>
      <button type="button" onClick={async () => {
        const [selected] = await choose('project');
        if (selected) { setPath(selected); if (!name) setName(fileName(selected)); }
      }}>选择项目文件夹</button>
    </div>
    <DetailFields value={details} onChange={setDetails} contacts={contacts} />
    <div className="wb-form-actions"><button className="primary" type="submit">保存项目</button></div>
  </form>;
}

function parseLength(input: string): number | undefined {
  const parts = input.trim().split(':');
  if (!input.trim()) return undefined;
  if (parts.length > 3 || parts.some(part => !/^\d+$/.test(part))) return NaN;
  for (const part of parts.slice(1)) if (+part >= 60) return NaN;
  const seconds = parts.reduce((total, part) => total * 60 + +part, 0);
  return Number.isSafeInteger(seconds) && seconds <= 4_294_967_295 ? seconds : NaN;
}

export function WorkForm({ project, work, contacts, save, saved }: KeepResult & {
  project: Project; work?: Work; contacts: Contacts; save: Commit;
}) {
  const [name, setName] = useState(work?.name ?? '');
  const [length, setLength] = useState(work?.durationOverrideSeconds != null ? duration(work.durationOverrideSeconds) : '');
  const [period, setPeriod] = useState(work?.monthOverride ?? '');
  const [details, setDetails] = useState(work?.details ?? emptyDetails());
  const seconds = parseLength(length);
  const measured = work ? final(work)?.durationSeconds : undefined;
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    if (Number.isNaN(seconds)) return;
    const id = await save({ type: 'saveWork', projectId: project.id, id: work?.id ?? null, name, durationSeconds: seconds ?? null, month: period || null, details });
    if (id) saved(id);
  }}>
    <label className="wb-field"><span>作品名称</span><input required maxLength={160} value={name} onChange={event => setName(event.target.value)} autoFocus /></label>
    <div className="wb-field-grid">
      <label className="wb-field"><span>手填时长</span><input value={length} onChange={event => setLength(event.target.value)} placeholder={measured == null ? '例如 03:08' : duration(measured)} aria-invalid={Number.isNaN(seconds)} /></label>
      <div className="wb-field"><span>统计月份（默认随项目）</span><MonthSelect value={period} onChange={setPeriod} emptyLabel="随项目月份" /></div>
    </div>
    {Number.isNaN(seconds) && <p className="wb-error">请输入分:秒、时:分:秒或秒数。</p>}
    <DetailFields value={details} onChange={setDetails} contacts={contacts} inherit />
    <div className="wb-form-actions"><button className="primary" type="submit" disabled={Number.isNaN(seconds)}>保存作品</button></div>
  </form>;
}

export function ReworkForm({ project, change, record, month, save, saved }: KeepResult & {
  project: Project; change?: Change; record?: Rework; month: string; save: Commit;
}) {
  const [date, setDate] = useState(record?.date ?? change?.date ?? (localDate().startsWith(month) ? localDate() : `${month}-01`));
  const [notes, setNotes] = useState(record?.notes ?? '');
  const [workId, setWorkId] = useState(record?.workId ?? '');
  const [videoId, setVideoId] = useState(record?.videoId ?? '');
  const work = project.works.find(work => work.id === workId);
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    const id = await save({ type: 'saveRework', projectId: project.id, changeId: change?.id ?? null, reworkId: record?.id ?? null,
      date, notes, workId: workId || null, videoId: videoId || null });
    if (id) saved(id);
  }}>
    <label className="wb-field"><span>返工日期</span><input type="date" value={date} onChange={event => setDate(event.target.value)} required /></label>
    <div className="wb-field"><span>关联作品</span>
      <RecordSelector compact closeOnSelect align="start" label="关联作品" value={workId}
        onChange={id => { setWorkId(id); setVideoId(''); }}
        options={[{ value: '', label: '不关联作品' }, ...project.works.map(work => ({ value: work.id, label: work.name }))]} />
    </div>
    {work?.videos.length ? <div className="wb-field"><span>关联样片版本</span>
      <RecordSelector compact closeOnSelect align="start" label="关联样片版本" value={videoId} onChange={setVideoId}
        options={[{ value: '', label: '不关联样片' }, ...work.videos.map(video => ({ value: video.id, label: `${video.name} · ${sizeLabel(video.size)}` }))]} />
    </div> : null}
    <label className="wb-field"><span>本次改动</span><textarea rows={4} maxLength={3000} value={notes} onChange={event => setNotes(event.target.value)} /></label>
    <div className="wb-form-actions"><button type="submit" className="primary">保存返工</button></div>
  </form>;
}

export function CategoryForm({ categories, category, save, saved }: KeepResult & {
  categories: Category[]; category?: Category; save: Commit;
}) {
  const [name, setName] = useState(category?.name ?? '');
  const [color, setColor] = useState(category?.color ?? '#7857dc');
  const [position, setPosition] = useState(category ? categories.findIndex(c => c.id === category.id) : categories.length);
  return <form className="wb-fields" onSubmit={async event => {
    event.preventDefault();
    const id = await save({ type: 'saveCategory', id: category?.id ?? null, name, color, position });
    if (id) saved(id);
  }}>
    <label className="wb-field"><span>分类名称</span><input required maxLength={160} value={name} onChange={event => setName(event.target.value)} autoFocus /></label>
    <div className="wb-field-grid">
      <label className="wb-field"><span>颜色</span><input type="color" value={color} onChange={event => setColor(event.target.value)} /></label>
      <label className="wb-field"><span>分区顺序</span><input type="number" min={1} max={categories.length + (category ? 0 : 1)} value={position + 1} onChange={event => setPosition(Math.max(0, +event.target.value - 1))} required /></label>
    </div>
    <div className="wb-form-actions"><button type="submit" className="primary">保存分类</button></div>
  </form>;
}
