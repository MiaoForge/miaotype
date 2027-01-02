import { useMemo, useState, type FormEvent } from "react";
import { Divider, PageCard, SegGroup, SwitchRow, ToggleSwitch } from "../components/Controls";
import { CloseIcon, NavIcon, SearchIcon } from "../components/Icons";
import type {
  FillerAdaptLevel,
  LearningCenterDto,
  LearningRuleDto,
  LearningRuleState,
  SettingsDto,
} from "../types/settings";

type LearningFilter = "all" | LearningRuleState;

interface LearningPageProps {
  settings: SettingsDto;
  center: LearningCenterDto | null;
  loading: boolean;
  busy: boolean;
  error: string | null;
  onRefresh: () => void;
  onSetPaused: (paused: boolean) => void;
  onRevoke: (from: string, to: string) => void;
  onIgnore: (from: string, to: string) => void;
  onUnignore: (from: string, to: string) => void;
  onAsTerm: (from: string, to: string) => void;
  onAlwaysReplace: (from: string, to: string) => void;
  onAdoptFiller: (word: string, level: FillerAdaptLevel) => void;
  onRevokeFiller: (word: string) => void;
  onAdoptLayout: (key: string) => void;
  onRevokeLayout: (key: string) => void;
  onResetAdaptations: () => void;
  onClearAuto: () => void;
  onUpdateExamples: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

function stateBadgeClass(state: LearningRuleState): string {
  switch (state) {
    case "active":
      return "badge badge-green";
    case "candidate":
      return "badge badge-alias";
    case "conflict":
      return "badge badge-amber";
    case "ignored":
      return "badge badge-muted";
  }
}

export function filterLearningRules(
  rules: LearningRuleDto[],
  filter: LearningFilter,
  query: string,
): LearningRuleDto[] {
  const q = query.trim().toLowerCase();
  return rules.filter((r) => {
    if (filter !== "all" && r.state !== filter) return false;
    if (!q) return true;
    return (
      r.from.toLowerCase().includes(q) ||
      r.to.toLowerCase().includes(q) ||
      r.source_label.toLowerCase().includes(q) ||
      r.reason.toLowerCase().includes(q)
    );
  });
}

export function LearningPage({
  settings,
  center,
  loading,
  busy,
  error,
  onRefresh,
  onSetPaused,
  onRevoke,
  onIgnore,
  onUnignore,
  onAsTerm,
  onAlwaysReplace,
  onAdoptFiller,
  onRevokeFiller,
  onAdoptLayout,
  onRevokeLayout,
  onResetAdaptations,
  onClearAuto,
  onUpdateExamples,
}: LearningPageProps) {
  const [filter, setFilter] = useState<LearningFilter>("all");
  const [query, setQuery] = useState("");
  const [confirmClear, setConfirmClear] = useState(false);
  const [adding, setAdding] = useState(false);
  const [spoken, setSpoken] = useState("");
  const [polished, setPolished] = useState("");
  const [exampleError, setExampleError] = useState<string | null>(null);

  const rules = center?.rules ?? [];
  const counts = useMemo(() => {
    const out = { all: rules.length, active: 0, candidate: 0, conflict: 0, ignored: 0 };
    for (const r of rules) {
      out[r.state] += 1;
    }
    return out;
  }, [rules]);

  const filteredRules = useMemo(() => filterLearningRules(rules, filter, query), [rules, filter, query]);

  const corrupted = Boolean(center?.corrupted);
  const paused = Boolean(center?.paused);
  const actionsDisabled = busy || corrupted || !center;

  const handleAddExample = (e: FormEvent) => {
    e.preventDefault();
    const s = spoken.trim();
    const p = polished.trim();
    if (!s || !p) {
      setExampleError("请同时填写原话与你的改稿");
      return;
    }
    if (s === p) {
      setExampleError("原话与改稿相同，无需收藏");
      return;
    }
    if (settings.style.examples.length >= 8) {
      setExampleError("手动收藏范例最多保留 8 条，请先删除旧范例");
      return;
    }
    setExampleError(null);
    onUpdateExamples((prev) => ({
      ...prev,
      style: {
        ...prev.style,
        examples: [...prev.style.examples, { spoken: s, polished: p, enabled: true }],
      },
    }));
    setAdding(false);
    setSpoken("");
    setPolished("");
  };

  const adopted = (center?.adapted_filler_count ?? 0) + (center?.adapted_layout_count ?? 0);
  const examples = settings.style.examples;

  return (
    <div className="page learning-page">
      <div className="page-header-row">
        <h1 className="page-title" data-tauri-drag-region>
          学习中心
        </h1>
        <button
          type="button"
          className="btn btn-secondary"
          disabled={busy || loading}
          onClick={onRefresh}
        >
          {loading ? "刷新中…" : "刷新"}
        </button>
      </div>
      {corrupted && center?.error ? (
        <PageCard>
          <span className="error-text">{center.error}</span>
          <span className="subtle">
            文件位置：{center.learning_path}
            。修复或备份后点击“刷新”重新加载；手动词表与普通听写不受影响。
          </span>
        </PageCard>
      ) : null}

      {error ? (
        <div className="error-text" role="alert">
          {error}
        </div>
      ) : null}

      <PageCard>
        <SwitchRow
          title="自动学习"
          description={
            corrupted
              ? "学习文件损坏，已停止写入。"
              : !center
                ? loading
                  ? "正在读取学习状态…"
                  : "暂时无法读取学习状态"
                : paused
                  ? "已暂停记录新的修改，手动词表仍可用。"
                  : "从你确认的改词中学习，优先使用个人词表。"
          }
          checked={Boolean(center) && !paused && !corrupted}
          disabled={actionsDisabled}
          onChange={(enabled) => onSetPaused(!enabled)}
        />
        <Divider />
        {rules.length > 0 && (
          <div className="learning-filters">
            <SegGroup<LearningFilter>
              ariaLabel="学习记录筛选"
              value={filter}
              onChange={setFilter}
              options={[
                { value: "all", label: `全部 (${counts.all})` },
                { value: "active", label: `已启用 (${counts.active})` },
                { value: "candidate", label: `待确认 (${counts.candidate})` },
                { value: "conflict", label: `冲突 (${counts.conflict})` },
                { value: "ignored", label: `忽略 (${counts.ignored})` },
              ]}
            />
            <div className="search-wrap">
              <SearchIcon size={15} className="search-icon" />
              <input
                className="input search-input"
                type="search"
                aria-label="搜索学习记录"
                placeholder="搜索词对、来源或理由"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
          </div>
        )}
        {loading && !center ? (
          <div className="empty-hint">正在加载学习记录…</div>
        ) : !center || corrupted ? null : filteredRules.length === 0 ? (
          <div className="learning-empty">
            <NavIcon id={rules.length ? "glossary" : "learning"} size={24} />
            <span className="card-title">{rules.length ? "没有匹配的记录" : "还没有改词记录"}</span>
            <span className="muted">
              {rules.length
                ? "换个关键词或筛选条件试试。"
                : paused
                  ? "恢复自动学习后，新记录会显示在这里。"
                  : "在草稿里改词并确认后，可以在这里查看和管理。"}
            </span>
          </div>
        ) : (
          <div className="learning-list">
            {filteredRules.map((rule) => (
              <div key={`${rule.state}:${rule.from}->${rule.to}`} className="learning-item">
                <div className="card-head">
                  <div className="settings-actions">
                    <span className="card-title">
                      {rule.from} → {rule.to}
                    </span>
                    <span className={stateBadgeClass(rule.state)}>{rule.state_label}</span>
                    {rule.state === "candidate" && !rule.auto_promotable ? (
                      <span className="badge badge-muted">仅供点选</span>
                    ) : null}
                  </div>
                  <span className="subtle">
                    {rule.source_label}
                    {" · "}
                    {rule.state === "candidate" && rule.auto_promotable
                      ? `${rule.count}/${rule.threshold}`
                      : `${rule.count} 次`}
                    {" · "}
                    {rule.last_seen_label}
                  </span>
                </div>
                <div className="rule-detail">
                  <div className="subtle">
                    {rule.reason} · {rule.scope}
                  </div>
                  <div className="settings-actions rule-actions">
                    {rule.state === "candidate" ? (
                      <>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onRevoke(rule.from, rule.to)}
                        >
                          仅本次
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onAsTerm(rule.from, rule.to)}
                        >
                          作为术语
                        </button>
                        {rule.auto_promotable ? (
                          <button
                            type="button"
                            className="btn btn-accent"
                            disabled={actionsDisabled}
                            onClick={() => onAlwaysReplace(rule.from, rule.to)}
                          >
                            总是替换
                          </button>
                        ) : null}
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onIgnore(rule.from, rule.to)}
                        >
                          忽略
                        </button>
                      </>
                    ) : null}
                    {rule.state === "active" ? (
                      <>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onRevoke(rule.from, rule.to)}
                        >
                          撤销
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onIgnore(rule.from, rule.to)}
                        >
                          忽略
                        </button>
                      </>
                    ) : null}
                    {rule.state === "conflict" ? (
                      <>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onAsTerm(rule.from, rule.to)}
                        >
                          作为术语
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onRevoke(rule.from, rule.to)}
                        >
                          撤销
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onIgnore(rule.from, rule.to)}
                        >
                          忽略
                        </button>
                      </>
                    ) : null}
                    {rule.state === "ignored" ? (
                      <button
                        type="button"
                        className="btn btn-secondary"
                        disabled={actionsDisabled}
                        onClick={() => onUnignore(rule.from, rule.to)}
                      >
                        撤销忽略
                      </button>
                    ) : null}
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}
      </PageCard>

      <PageCard>
        <div className="card-row">
          <div className="stack-xs">
            <span className="card-title">口癖与排版</span>
            <span className="muted">
              {center?.style_suggestions.length
                ? "采纳后仅在本机生效，手动设置优先。"
                : "经常删掉的口癖和调整的排版会出现在这里，采纳后才生效。"}
            </span>
          </div>
          {adopted > 0 && (
            <button
              type="button"
              className="btn btn-secondary"
              disabled={actionsDisabled}
              title="只撤销已采纳的口癖和排版偏好，保留观察记录"
              onClick={onResetAdaptations}
            >
              撤销全部采纳 ({adopted})
            </button>
          )}
        </div>
        {center?.style_suggestions.some((s) => s.kind === "filler") && (
          <div className="subtle">保守清理重复口癖，适中加上句首停顿，积极还会清理句中犹豫词。</div>
        )}
        {center?.style_suggestions.map((sug) => (
          <div key={`${sug.kind}:${sug.key}`} className="card-row suggestion-row">
            <div className="stack-xs">
              <span className="card-title">{sug.label}</span>
              <span className="subtle" title={`${sug.reason} · ${sug.scope}`}>
                {sug.kind === "filler" ? "手动删除" : "手动调整"} {sug.count} 次
              </span>
              {sug.overridden_by_setting && sug.override_note && (
                <span className="subtle override-note">{sug.override_note}</span>
              )}
            </div>
            {sug.kind === "filler" ? (
              <SegGroup<FillerAdaptLevel | "off">
                ariaLabel={`${sug.label}清理强度`}
                disabled={actionsDisabled}
                value={sug.adopted ? (sug.level ?? "light") : "off"}
                onChange={(level) => {
                  if (level === "off") {
                    if (sug.adopted) onRevokeFiller(sug.key);
                  } else if (!sug.adopted || sug.level !== level) {
                    onAdoptFiller(sug.key, level);
                  }
                }}
                options={[
                  { value: "off", label: "仅观察" },
                  { value: "light", label: "保守" },
                  { value: "medium", label: "适中" },
                  { value: "strong", label: "积极" },
                ]}
              />
            ) : (
              <ToggleSwitch
                label={sug.label}
                checked={sug.adopted}
                disabled={actionsDisabled}
                onChange={(enabled) => (enabled ? onAdoptLayout(sug.key) : onRevokeLayout(sug.key))}
              />
            )}
          </div>
        ))}
      </PageCard>

      <PageCard>
        <div className="card-row">
          <div className="stack-xs">
            <div className="settings-actions">
              <span className="card-title">风格示例</span>
              <span className="badge badge-muted">{examples.length} / 8</span>
            </div>
            <span className="muted">用原话和改稿示范你喜欢的表达。仅手动收藏，供本机整理使用。</span>
          </div>
          <button
            type="button"
            className={adding ? "btn btn-secondary" : "btn btn-accent"}
            aria-expanded={adding}
            disabled={!adding && examples.length >= 8}
            onClick={() => {
              setAdding(!adding);
              setExampleError(null);
            }}
          >
            {adding ? "取消" : "添加示例"}
          </button>
        </div>
        {adding && (
          <form className="example-form" onSubmit={handleAddExample}>
            <label className="stack-xs muted">
              口述原话
              <textarea
                className="input"
                rows={2}
                autoFocus
                value={spoken}
                onChange={(e) => setSpoken(e.target.value)}
              />
            </label>
            <label className="stack-xs muted">
              期望改稿
              <textarea
                className="input"
                rows={2}
                value={polished}
                onChange={(e) => setPolished(e.target.value)}
              />
            </label>
            <div className="card-head">
              <span role="alert" className="error-text">
                {exampleError}
              </span>
              <button type="submit" className="btn btn-accent">
                收藏示例
              </button>
            </div>
          </form>
        )}
        {examples.length > 0 ? (
          <div className="style-example-list">
            {settings.style.examples.map((ex, idx) => (
              <div
                key={`${idx}-${ex.spoken}`}
                className="style-example-card"
                style={ex.enabled ? undefined : { opacity: 0.6 }}
              >
                <div className="model-info">
                  <div className="preview-raw">
                    原话：{ex.spoken}{" "}
                    {ex.enabled ? null : <span className="badge badge-muted">已停用</span>}
                  </div>
                  <div className="preview-out">你的改稿：{ex.polished}</div>
                </div>
                <div className="settings-actions">
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() =>
                      onUpdateExamples((prev) => ({
                        ...prev,
                        style: {
                          ...prev.style,
                          examples: prev.style.examples.map((item, i) =>
                            i === idx ? { ...item, enabled: !item.enabled } : item,
                          ),
                        },
                      }))
                    }
                  >
                    {ex.enabled ? "停用" : "启用"}
                  </button>
                  <button
                    type="button"
                    className="icon-remove-btn"
                    aria-label="删除范例"
                    title="删除范例"
                    onClick={() =>
                      onUpdateExamples((prev) => ({
                        ...prev,
                        style: {
                          ...prev.style,
                          examples: prev.style.examples.filter((_, i) => i !== idx),
                        },
                      }))
                    }
                  >
                    <CloseIcon size={14} />
                  </button>
                </div>
              </div>
            ))}
          </div>
        ) : null}
      </PageCard>
      <PageCard>
        <div className="card-row">
          <div className="stack-xs">
            <span className="card-title">学习数据</span>
            <span className="muted">改词记录和场景偏好只保存在本机。</span>
          </div>
          {!confirmClear && (
            <button
              type="button"
              className="btn btn-secondary"
              disabled={actionsDisabled}
              onClick={() => setConfirmClear(true)}
            >
              清空自动数据
            </button>
          )}
        </div>
        {confirmClear && (
          <div className="stack-xs">
            <span className="muted">
              将删除自动规则、候选、冲突、忽略、来源屏蔽和观察统计。保留暂停状态、已采纳偏好、手动配置和风格示例。此操作无法撤销。
            </span>
            <div className="settings-actions rule-actions">
              <button
                type="button"
                className="btn btn-secondary"
                disabled={busy}
                onClick={() => setConfirmClear(false)}
              >
                取消
              </button>
              <button
                type="button"
                className="btn btn-danger"
                disabled={actionsDisabled}
                onClick={() => {
                  setConfirmClear(false);
                  onClearAuto();
                }}
              >
                确认清空
              </button>
            </div>
          </div>
        )}
        <Divider />
        <details className="learning-help">
          <summary>了解自动学习</summary>
          <p>
            喵言会跳过敏感内容和改变原意的修改。拼写和音译修正可以形成规则，与个人词表冲突时暂停使用。
          </p>
          <p>
            易混词累计两次后只提供点选建议，并暂停自动投递。附近的词只用于临时排序，重启后重置。按场景统计的确认次数会保留。
          </p>
        </details>
      </PageCard>
    </div>
  );
}
