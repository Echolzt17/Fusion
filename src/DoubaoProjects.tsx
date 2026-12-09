import { useState } from 'react';
import { Modal } from './Modal';

export type DoubaoProject = { id: string; name: string; directory: string; accountId: string };
type Owner = { id: string; name: string; paused: boolean; verifiedAt: number | null; bindingError?: string | null };

export function DoubaoProjects({ projects, error, accounts, active, disabled, onAction }: {
  projects: DoubaoProject[];
  error?: string;
  accounts: Owner[];
  active?: string | null;
  disabled: boolean;
  onAction: (action: string, id?: string, name?: string, path?: string) => Promise<boolean>;
}) {
  const [editing, setEditing] = useState(false);
  const [owner, setOwner] = useState('');
  const [name, setName] = useState('');
  const [path, setPath] = useState('');
  const [removing, setRemoving] = useState<DoubaoProject | null>(null);
  const owners = accounts.filter(a => !!a.verifiedAt && !a.paused && !a.bindingError);
  return <section className="local-projects-card" aria-label="豆包本机项目">
    <div className="section-head"><h2>本机项目</h2><button disabled={disabled || !!error || !owners.length} onClick={() => {
      setOwner(owners.find(a => a.id === active)?.id ?? owners[0]?.id ?? '');
      setName(''); setPath(''); setEditing(true);
    }}>添加本机项目</button></div>
    <p>这里保存项目目录和所属账号。豆包原有项目和聊天仍在原账号的官方客户端里。</p>
    {error ? <p role="alert">{error}</p> : !projects.length && <p className="hint">还没有本机项目。完成账号绑定后，可以添加已有目录。</p>}
    {!!projects.length && <ul className="local-project-list">{projects.map(project => {
      const account = accounts.find(a => a.id === project.accountId);
      return <li key={project.id}>
        <div><strong>{project.name}</strong><p>{project.directory}</p><small>{account?.name ?? '原账号已移除'}</small></div>
        <div className="button-row">
          <button disabled={disabled} onClick={() => void onAction('openProjectFolder', project.id)}>打开文件夹</button>
          <button title="切换到原账号的豆包项目页面，请先保存输入" disabled={disabled || !account || account.paused} onClick={() => void onAction('openProjectOwner', project.id)}>查看原账号项目</button>
          <button disabled={disabled} onClick={() => setRemoving(project)}>移除记录</button>
        </div>
      </li>;
    })}</ul>}
    {editing && <Modal label="添加豆包本机项目" busy={disabled} onClose={() => setEditing(false)}>
      <form className="modal small" onSubmit={async e => {
        e.preventDefault();
        if (await onAction('addProject', owner, name.trim(), path.trim())) setEditing(false);
      }}>
        <h2>添加本机项目</h2>
        <label htmlFor="doubao-project-name">项目名称</label>
        <input id="doubao-project-name" required maxLength={80} value={name} onChange={e => setName(e.target.value)} />
        <label htmlFor="doubao-project-path">本机目录</label>
        <input id="doubao-project-path" required value={path} onChange={e => setPath(e.target.value)} />
        <label htmlFor="doubao-project-owner">所属账号</label>
        <select id="doubao-project-owner" value={owner} onChange={e => setOwner(e.target.value)}>
          {owners.map(a => <option key={a.id} value={a.id}>{a.name}</option>)}
        </select>
        <div className="button-row"><button type="button" disabled={disabled} onClick={() => setEditing(false)}>取消</button>
          <button type="submit" disabled={disabled || !name.trim() || !path.trim() || !owner}>保存项目</button></div>
      </form>
    </Modal>}
    {removing && <Modal label="移除豆包本机项目" busy={disabled} onClose={() => setRemoving(null)}>
      <div className="modal small"><h2>移除「{removing.name}」的本机记录？</h2><p>目录中的文件及豆包官方项目会保留。</p>
        <div className="button-row"><button disabled={disabled} onClick={() => setRemoving(null)}>取消</button>
          <button disabled={disabled} onClick={async () => { if (await onAction('removeProject', removing.id)) setRemoving(null); }}>移除记录</button></div>
      </div>
    </Modal>}
  </section>;
}
