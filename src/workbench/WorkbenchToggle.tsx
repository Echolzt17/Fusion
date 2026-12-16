import './workbench-toggle.css';

export function WorkbenchToggle({ active, onToggle }: { active: boolean; onToggle: () => void }) {
  return <button type="button" className="workbench-toggle" aria-label="个人工作台" aria-pressed={active}
    title={active ? '返回原页面' : '进入个人工作台'} onClick={onToggle}>
    <img src="/workbench-toggle.svg" alt="" width={26} height={26} />
    <span className="workbench-toggle-label" aria-hidden="true">{active ? '返回' : '工作台'}</span>
    <span className="workbench-toggle-action" aria-hidden="true">{active ? '返回' : '进入'}</span>
  </button>;
}
