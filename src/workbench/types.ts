export type Category = { id: string; name: string; color: string };
export type Publication = { platform: string; account: string; accountName: string; date: string };
export type Credit = { role: string; person: string };
export type Details = { publication: Publication; credits: Credit[]; notes: string };
export type Video = {
  id: string; path: string; name: string; size: number; durationSeconds: number | null;
  width: number | null; height: number | null;
};
export type Work = {
  id: string; name: string; videos: Video[]; finalVideoId: string | null;
  durationOverrideSeconds: number | null; monthOverride: string | null; details: Details;
};
export type Origin = { path: string; key: string };
export type Project = {
  id: string; name: string; categoryId: string; created: string | null; month: string | null;
  details: Details; origins: Origin[]; works: Work[];
};
export type ProjectIndex = Pick<Project, 'id' | 'name' | 'month'> & { paths?: string[] };
export type Candidate = {
  id: string; name: string; origin: Origin; created: string | null; categoryId: string;
  evidence: string; conflict: boolean;
};
export type Change = { id: string; projectId: string; date: string };
export type Rework = { id: string; projectId: string; date: string; notes: string; workId: string | null; videoId: string | null };
export type ArchiveKind = 'workbook' | 'samples' | 'full';
export type Archive = { id: string; month: string; kind: ArchiveKind; at: number; path: string };
export type Totals = { projects: number; works: number; durationSeconds: number | null; unknownDurations: number; reworks: number };
export type MonthTotal = { month: string; totals: Totals };
export type Contacts = { publications: Publication[]; people: string[] };
export type Snapshot = {
  revision: number; month: string; roots: string[]; destination: string | null;
  categories: Category[]; projects: Project[]; projectIndex: ProjectIndex[]; candidates: Candidate[];
  changes: Change[]; reworks: Rework[]; exports: Archive[]; lastScan: number | null;
  contacts: Contacts; totals: Totals; byType: { id: string; totals: Totals }[];
  year: MonthTotal[]; trend: MonthTotal[];
};
export type ScanAction = 'start' | 'pause' | 'resume' | 'stop';
export type Status = {
  revision: number;
  scan: {
    phase: 'idle' | 'running' | 'pausing' | 'paused' | 'stopping' | 'stopped' | 'finished' | 'failed';
    checked: number; classified: number; skipped: number; currentRoot: string;
    startedAt: number | null; error: string | null;
  };
  export: {
    phase: '' | 'running' | 'finished' | 'failed' | 'cancelled'; description: string; done: number;
    total: number; result: Archive | null; error: string | null;
  };
};

export const emptyDetails = (): Details => ({ publication: { platform: '', account: '', accountName: '', date: '' }, credits: [], notes: '' });
export const duration = (seconds: number | null | undefined) => {
  if (seconds == null) return '—';
  const pad = (n: number) => String(n).padStart(2, '0');
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  return [hours ? String(hours) : null, pad(minutes), pad(seconds % 60)].filter(value => value != null).join(':');
};
export const final = (work: Work) => work.videos.find(v => v.id === work.finalVideoId);
export const workDuration = (work: Work) => work.durationOverrideSeconds ?? final(work)?.durationSeconds ?? null;
export const sumDuration = (works: Work[]) => {
  const values = works.map(workDuration).filter((value): value is number => value != null);
  return values.length ? values.reduce((a, b) => a + b, 0) : null;
};
export const localDate = (date = new Date()) => [
  date.getFullYear().toString().padStart(4, '0'), String(date.getMonth() + 1).padStart(2, '0'), String(date.getDate()).padStart(2, '0'),
].join('-');
export const periodLabel = (period: string) => `${period.slice(0, 4)} 年 ${+period.slice(5)} 月`;
export const todayMonth = () => localDate().slice(0, 7);
export const fileName = (path: string) => path.split(/[\\/]/).filter(Boolean).at(-1) ?? path;
export const archiveName: Record<ArchiveKind, string> = { workbook: '导出 Excel', samples: '整理样片', full: '生成归档文件夹' };
export const dateTime = (timestamp: number) => new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' }).format(timestamp * 1000);
export const sizeLabel = (bytes: number) => {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
};
export const isVideoPath = (path: string) => /\.(mp4|mov|m4v|mxf|mkv|webm|avi|wmv|mts|m2ts|mpg|mpeg|flv|3gp|ts)$/i.test(path);

export type Edit =
  | { type: 'setRoots'; paths: string[] }
  | { type: 'setDestination'; path: string }
  | { type: 'saveCategory'; id: string | null; name: string; color: string; position: number }
  | { type: 'saveProject'; id: string | null; name: string; categoryId: string; created: string | null; month: string | null; path: string | null; details: Details }
  | { type: 'moveProjects'; ids: string[]; categoryId: string; remember: boolean }
  | { type: 'removeProject'; id: string }
  | { type: 'mergeProject'; fromId: string; toId: string }
  | { type: 'splitProject'; id: string; name: string; workIds: string[] }
  | { type: 'resolveCandidate'; id: string; choice: 'accept' | 'ignore' | 'attach'; categoryId?: string; projectId?: string; period?: string }
  | { type: 'saveWork'; projectId: string; id: string | null; name: string; durationSeconds: number | null; month: string | null; details: Details }
  | { type: 'setFinalVideo' | 'removeVideo'; projectId: string; workId: string; videoId: string }
  | { type: 'combineWorks'; projectId: string; fromId: string; toId: string }
  | { type: 'removeWork'; projectId: string; workId: string }
  | { type: 'saveRework'; projectId: string; changeId: string | null; reworkId: string | null; date: string; notes: string; workId: string | null; videoId: string | null }
  | { type: 'dismissChange' | 'removeRework'; id: string };
