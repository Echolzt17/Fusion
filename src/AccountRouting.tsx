import type { Account, Log } from './PoolTelemetry';
import type { SelectionPolicy } from './PrioritySelector';

const selection: Record<string, string> = {
  bound_account: '保留本轮或上下文所属账号',
  existing_chat: '沿用本聊天账号，尚未触发切换条件',
  new_chat: '新聊天按额度与并发负载分配',
  current_preference: '按当前调度策略选用账号',
  manual_preference: '使用手动优先账号',
  low_quota_switch: '候选余量不超过 5%，已选择额度充足的备用账号',
  unavailable_switch: '原聊天账号不可用，已选择备用账号',
  request_fallback: '前一候选授权失败或明确拒绝，本请求已选择备用账号',
  capacity_fallback: '首选账号并发已满，已选择空闲账号',
};
const routing: Record<string, string> = {
  portable: '完整可读的新用户轮次，允许按策略选择账号',
  bound_turn: '同一轮次保持原账号',
  missing_chat_identity: '缺少聊天标识，不能安全跨账号接力',
  server_reference: '包含账号专属引用，保持原账号',
  missing_history: '缺少完整历史，保持原账号',
  tool_continuation: '工具执行中的续轮保持原账号',
  encrypted_history: '包含无法安全迁移的密文历史，保持原账号',
  unsupported_control: '历史控制信息尚不支持跨账号接力',
  unsupported_content: '历史内容尚不支持跨账号接力',
  incomplete_tools: '工具链尚未闭合，保持原账号',
  unsupported_item: '历史项目尚不支持跨账号接力',
};
export function requestSelectionText(log: Log): string {
  const d = log.diagnostic;
  return [d?.selection ? selection[d.selection] : null, d?.routing ? routing[d.routing] : null].filter(Boolean).join('；') || '历史未记录选用依据，无法确认是否满足切换条件';
}
// Request start order, not completion order; model checks must never stand in for business.
export function latestBusinessRequest(logs: Log[]): Log | undefined {
  return logs.filter(log => log.operation !== 'models').reduce<Log | undefined>((last, log) =>
    !last || (log.startedAt ?? log.at * 1000) > (last.startedAt ?? last.at * 1000) ? log : last, undefined);
}
export function AccountRouting({ log, accounts, policy, stale }: { log?: Log; accounts: Account[]; policy: SelectionPolicy; stale: boolean }) {
  const account = accounts.find(a => a.id === log?.account);
  return <div className="account-routing" aria-label="账号分配状态">
    <p>{policy === 'auto' ? '自动分配：新聊天按额度与负载选择；已有聊天在可安全切换且余量不超过 5% 时接力。' : '按所选策略分配；已有聊天仍需满足安全切换条件。'}</p>
    <p>最近已记录业务请求：<strong>{!log ? '暂无记录' : !log.account ? '未分配账号' : account?.email || '账号已移除'}</strong>{log && <> · {new Date((log.startedAt ?? log.at * 1000)).toLocaleString('zh-CN', { hour12: false })}</>}{stale && ' · 读取失败，保留上次记录'}</p>
    {log && <p>{requestSelectionText(log)}{log.diagnostic?.execution?.upstreamAttempted === false && '；本次未发送上游'}。</p>}
    <small>调度首选不代表每条请求的使用账号；并发请求可使用不同账号，逐条归属见请求日志。</small>
  </div>;
}
