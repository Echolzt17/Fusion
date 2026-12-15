import type { Log } from './PoolTelemetry';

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
  completed_tool_step: '工具结果齐全，可在原聊天继续下一步',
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
  const rollover = d?.rollover;
  const reasons: Record<string, string> = {
    low_quota: '原账号额度不足',
    account_unavailable: '原账号不可用',
    authorization_unavailable: '原账号无法取得授权',
    quota_refusal: '原账号明确拒绝额度',
    authorization_refusal: '原账号明确拒绝授权',
  };
  const handover = rollover
    ? `${reasons[rollover.reason] ?? '原账号无法继续'}，${rollover.completed ? '已由备用账号接续' : '备用账号尚未完成本步骤'}（${rollover.attempts} 次尝试，${(rollover.elapsedMs / 1000).toFixed(1)} 秒）`
    : null;
  return [handover, d?.selection ? selection[d.selection] : null, d?.routing ? routing[d.routing] : null]
    .filter(Boolean).join('；') || '历史未记录选用依据，无法确认是否满足切换条件';
}
// Request start order, not completion order; model checks must never stand in for business.
export function latestBusinessRequest(logs: Log[]): Log | undefined {
  return logs.filter(log => log.operation !== 'models').reduce<Log | undefined>((last, log) =>
    !last || (log.startedAt ?? log.at * 1000) > (last.startedAt ?? last.at * 1000) ? log : last, undefined);
}
