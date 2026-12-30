import { quotaPercent } from './quota';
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
  tool_continuation: '本步骤尚未满足换号条件，保持原账号',
  encrypted_history: '包含无法安全迁移的密文历史，保持原账号',
  unsupported_control: '历史控制信息尚不支持跨账号接力',
  unsupported_content: '历史内容尚不支持跨账号接力',
  incomplete_tools: '工具链尚未闭合，保持原账号',
  unsupported_item: '历史项目尚不支持跨账号接力',
};
export function requestSelectionText(log: Log): string {
  const d = log.diagnostic;
  if (d?.continuity?.prior) return '上一请求的执行结果尚未确认，本次已在本机拦截，未发送上游';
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
  const q = d?.quotaDecision;
  const policies: Record<string, string> = {
    auto: '自动', subscription_desc: '高订阅优先', subscription_asc: '低订阅优先',
    quota_desc: '高额度优先', quota_asc: '低额度优先',
  };
  const evidence = q && [
    policies[q.policy],
    q.remainingPercent == null ? '原账号余量未知'
      : q.remainingPercent > 0 && q.remainingPercent < 1 ? '原账号余量不足 1%'
      : '原账号剩余 ' + quotaPercent(q.remainingPercent),
    q.lowQuotaHandoff ? '低额度接力已开启（≤ ' + q.reservePercent + '%）' : '低额度接力已关闭',
    q.lowQuotaHandoff && d.routing && ['portable', 'completed_tool_step'].includes(d.routing)
      && q.remainingPercent != null && q.remainingPercent <= q.reservePercent && !q.backupAvailable
      && !rollover ? '没有余量超过门槛的空闲备用账号' : null,
  ].filter(Boolean).join('，');
  return [handover, !rollover && d?.selection ? selection[d.selection] : null, d?.routing ? routing[d.routing] : null, evidence]
    .filter(Boolean).join('；') || '历史未记录选用依据，无法确认是否满足切换条件';
}

const blockers: Record<string, string> = {
  encrypted_agent: '协作消息含有原账号专属密文',
  encrypted_arguments: '工具参数中有无法核对的加密内容',
  unverified_envelope: '这项加密记录无法与原聊天已完成的可读内容核对',
  unknown_reasoning: '无法确认推理记录的原账号',
  compaction: '压缩历史缺少可独立使用的完整内容',
  remote_search: '网页搜索依赖原账号的服务端记录',
  image_reference: '图片或文件依赖原账号的引用',
  turn_mismatch: '当前步骤仍归属原轮次',
  incomplete_tools: '工具调用和结果未完整配对',
  unsupported_tail: '最后一项无法确认为新消息或已完成的工具步骤',
  no_turn_owner: '找不到本次工具步骤的原轮次归属',
};
export function recentHandoffReason(route?: string | null, blocker?: string | null) {
  if (blocker && blockers[blocker]) return blockers[blocker];
  if (route === 'portable' || route === 'completed_tool_step') return '上一步允许接力，下一步会重新核对';
  return (route && routing[route]) || '上一步未记录接力条件';
}
const checkpoints: Record<string, string> = {
  expanded: '已用同一轮的完成记录补全历史',
  matched: '与本轮最近完成的步骤一致',
  missing: '没有可用的本轮记录',
  mismatch: '与最近的响应、轮次或账号不匹配',
  options_changed: '工具或请求选项已变化，无法补全历史',
  unsupported_delta: '本次增量内容无法安全合并',
  too_large: '合并后的历史超过内存检查点上限',
};

export function ContinuityDetails({ log }: { log: Log }) {
  const d = log.diagnostic;
  const info = d?.continuity;
  if (!info) return null;
  const prior = info.prior;
  if (prior) return <>
    <dt>关联请求</dt><dd>{prior.requestId}</dd>
    <dt>上一请求</dt><dd>{[
      prior.cancelled ? '已取消' : '执行结果待核对',
      prior.outputObserved && '已收到输出',
      prior.toolObserved && '已收到工具调用',
      prior.terminalReceived ? '已收到终止事件' : '未收到终止事件',
    ].filter(Boolean).join('，')}</dd>
    <dt>如何继续</dt><dd>先核对{prior.toolObserved ? '工具结果和已完成的操作' : '原请求进度'}，再在原聊天发一条新消息，说明从哪一步继续。</dd>
  </>;
  const remaining = d?.rollover?.remainingPercent;
  return <>
    {info.blocker && blockers[info.blocker] && <><dt>接力限制</dt><dd>{blockers[info.blocker]}</dd></>}
    {info.toolsPaired != null && <><dt>工具结果</dt><dd>{info.toolsPaired ? '调用与结果已配齐' : '未完整配对'}</dd></>}
    {info.verifiedItems > 0 && <><dt>可读历史</dt><dd>已核对 {info.verifiedItems} 项原聊天记录</dd></>}
    {info.checkpoint && checkpoints[info.checkpoint] && <><dt>检查点</dt><dd>{checkpoints[info.checkpoint]}</dd></>}
    {d?.rollover && <><dt>接力时余量</dt><dd>{remaining == null ? '备用账号余量未知' : '备用账号剩余 ' + quotaPercent(remaining)}</dd></>}
    {d?.execution?.upstreamAttempted && d.execution.firstByteReceived != null && d.execution.firstByteMs == null && <>
      <dt>上游数据</dt><dd>{d.execution.firstByteReceived ? '已收到首字节' : '未观察到首字节'}</dd>
    </>}
  </>;
}
// Request start order, not completion order; model checks must never stand in for business.
export function latestBusinessRequest(logs: Log[]): Log | undefined {
  return logs.filter(log => log.operation !== 'models').reduce<Log | undefined>((last, log) =>
    !last || (log.startedAt ?? log.at * 1000) > (last.startedAt ?? last.at * 1000) ? log : last, undefined);
}
