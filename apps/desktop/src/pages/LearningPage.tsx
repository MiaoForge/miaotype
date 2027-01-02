import { useMemo, useState, type FormEvent } from "react";
import { PageCard, SegGroup } from "../components/Controls";
import { CloseIcon, SearchIcon } from "../components/Icons";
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
      return "badge badge-term";
    case "candidate":
      return "badge badge-alias";
    case "conflict":
      return "badge badge-warn";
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

  const filteredRules = useMemo(
    () => filterLearningRules(rules, filter, query),
    [rules, filter, query],
  );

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
    setSpoken("");
    setPolished("");
  };

  return (
    <div className="page">
      <div className="page-header-row">
        <div>
          <h1 className="page-title" data-tauri-drag-region>学习中心</h1>
          <p className="page-sub">
            {corrupted
              ? "学习文件损坏，自动写入已冻结"
              : paused
                ? "自动学习已暂停（手动词表仍可用）"
                : "自动学习运行中（手动词表始终优先）"}
            {" · "}
            {counts.active} 已启用 · {counts.candidate} 待确认 · {counts.conflict} 冲突 ·{" "}
            {counts.ignored} 忽略
          </p>
        </div>
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap", justifyContent: "flex-end" }}>
          <button
            type="button"
            className="btn btn-secondary"
            disabled={busy || loading}
            onClick={onRefresh}
          >
            刷新
          </button>
          <button
            type="button"
            className={paused ? "btn btn-accent" : "btn btn-secondary"}
            disabled={actionsDisabled}
            onClick={() => onSetPaused(!paused)}
          >
            {paused ? "恢复学习" : "暂停学习"}
          </button>
          {confirmClear ? (
            <>
              <button
                type="button"
                className="btn btn-secondary"
                disabled={actionsDisabled}
                onClick={() => {
                  setConfirmClear(false);
                  onClearAuto();
                }}
              >
                确认清空
              </button>
              <button
                type="button"
                className="btn btn-secondary"
                disabled={busy}
                onClick={() => setConfirmClear(false)}
              >
                取消
              </button>
            </>
          ) : (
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
      </div>

      {corrupted && center?.error ? (
        <PageCard>
          <span className="error-text">{center.error}</span>
          <span className="subtle">
            文件位置：{center.learning_path}。修复或备份后点击“刷新”重新加载；手动词表与普通听写不受影响。
          </span>
        </PageCard>
      ) : null}

      {error ? (
        <div className="error-text" role="alert">
          {error}
        </div>
      ) : null}

      <PageCard>
        <div className="card-head" style={{ flexWrap: "wrap", gap: 10 }}>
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
          <div className="search-wrap" style={{ minWidth: 200, flex: 1 }}>
            <SearchIcon size={15} className="search-icon" />
            <input
              className="input search-input"
              type="search"
              placeholder="搜索词对、来源或理由…"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
        </div>

        <span className="subtle">
          分类顺序：敏感内容与意义变化跳过 → 拼写/音译修正 → 歧义候选（绝不自动晋升；累计 ≥2 次后仅在本机作为逐处点选易混词建议，含歧义建议时暂停自动投递；语境排序线索仅保存在进程内存加盐哈希、不落盘、不发远端，重启后重置） → 口癖统计 → 排版偏好统计。
          自动规则与手动 config.toml 分开保存，冲突时自动冻结且手动优先。
          「清空自动数据」会清空规则、待确认、冲突、忽略、来源屏蔽与观察次数，保留暂停状态、已采纳偏好、手动 config.toml 与收藏示例。
        </span>

        {loading && !center ? (
          <div className="empty-hint">正在加载学习记录…</div>
        ) : filteredRules.length === 0 ? (
          <div className="empty-hint">
            {rules.length === 0
              ? "暂无自动学习记录 · 编辑草稿或直贴观察到无冲突改词后会出现在这里"
              : "当前筛选下无匹配记录"}
          </div>
        ) : (
          <div className="stack-xs">
            {filteredRules.map((rule) => (
              <div key={`${rule.state}:${rule.from}->${rule.to}`} className="preview-well">
                <div className="card-head" style={{ gap: 8, flexWrap: "wrap" }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <span className="card-title">
                      {rule.from} → {rule.to}
                    </span>
                    <span className={stateBadgeClass(rule.state)}>{rule.state_label}</span>
                    {rule.state === "candidate" && !rule.auto_promotable ? (
                      <span className="badge badge-muted">歧义候选 · 不自动晋升</span>
                    ) : null}
                  </div>
                  <span className="subtle">
                    来源：{rule.source_label} · 次数：
                    {rule.state === "candidate" && rule.auto_promotable
                      ? `${rule.count}/${rule.threshold}`
                      : `${rule.count} 次`}
                    {" · "}最近：{rule.last_seen_label}
                  </span>
                </div>
                <div className="subtle">
                  理由：{rule.reason} · 范围：{rule.scope}
                </div>
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 6 }}>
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
            ))}
          </div>
        )}
      </PageCard>

      <PageCard>
        <div className="card-head" style={{ gap: 8, flexWrap: "wrap" }}>
          <div>
            <span className="section-label">
              风格适配建议（显式采纳才生效 · 已采纳{" "}
              {(center?.adapted_filler_count ?? 0) + (center?.adapted_layout_count ?? 0)} 项）
            </span>
            <div className="subtle">
              未采纳的统计绝不影响整理；已采纳偏好仅在本机生效且不改写手动 config.toml，显式开关/原声保留/只纠错始终优先。
              「恢复未适配」仅清空已采纳的口癖/排版偏好，保留学习规则、观察次数、忽略列表、手动配置与收藏示例。
            </div>
          </div>
          <button
            type="button"
            className="btn btn-secondary"
            disabled={
              actionsDisabled ||
              ((center?.adapted_filler_count ?? 0) === 0 &&
                (center?.adapted_layout_count ?? 0) === 0)
            }
            onClick={onResetAdaptations}
          >
            恢复未适配
          </button>
        </div>

        {center && center.style_suggestions.length > 0 ? (
          <div className="stack-xs">
            {center.style_suggestions.map((sug) => (
              <div key={`${sug.kind}:${sug.key}`} className="preview-well">
                <div className="card-head" style={{ gap: 8, flexWrap: "wrap" }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <span className="card-title">{sug.label}</span>
                    <span className="badge badge-muted">
                      {sug.kind === "filler" ? "口癖" : "排版"}
                    </span>
                    {sug.adopted ? (
                      <span className="badge badge-term">
                        {sug.kind === "filler"
                          ? `已采纳 · ${
                              sug.level === "strong"
                                ? "积极清理"
                                : sug.level === "medium"
                                  ? "适中清理"
                                  : "保守清理"
                            }`
                          : "已采纳"}
                      </span>
                    ) : (
                      <span className="badge badge-alias">仅观察</span>
                    )}
                  </div>
                  <span className="subtle">已观察 {sug.count} 次</span>
                </div>
                <div className="subtle">
                  {sug.reason} · 范围：{sug.scope}
                </div>
                {sug.overridden_by_setting && sug.override_note ? (
                  <div className="subtle" style={{ color: "var(--amber)" }}>
                    当前被显式设置覆盖：{sug.override_note}
                  </div>
                ) : null}
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 6 }}>
                  {sug.kind === "filler" ? (
                    <>
                      <button
                        type="button"
                        className={
                          sug.adopted && sug.level === "light"
                            ? "btn btn-accent"
                            : "btn btn-secondary"
                        }
                        disabled={actionsDisabled}
                        onClick={() => onAdoptFiller(sug.key, "light")}
                      >
                        采纳(保守)
                      </button>
                      <button
                        type="button"
                        className={
                          sug.adopted && sug.level === "medium"
                            ? "btn btn-accent"
                            : "btn btn-secondary"
                        }
                        disabled={actionsDisabled}
                        onClick={() => onAdoptFiller(sug.key, "medium")}
                      >
                        采纳(适中)
                      </button>
                      <button
                        type="button"
                        className={
                          sug.adopted && sug.level === "strong"
                            ? "btn btn-accent"
                            : "btn btn-secondary"
                        }
                        disabled={actionsDisabled}
                        onClick={() => onAdoptFiller(sug.key, "strong")}
                      >
                        采纳(积极)
                      </button>
                      {sug.adopted ? (
                        <button
                          type="button"
                          className="btn btn-secondary"
                          disabled={actionsDisabled}
                          onClick={() => onRevokeFiller(sug.key)}
                        >
                          撤销采纳
                        </button>
                      ) : null}
                    </>
                  ) : sug.adopted ? (
                    <button
                      type="button"
                      className="btn btn-secondary"
                      disabled={actionsDisabled}
                      onClick={() => onRevokeLayout(sug.key)}
                    >
                      撤销采纳
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn btn-accent"
                      disabled={actionsDisabled}
                      onClick={() => onAdoptLayout(sug.key)}
                    >
                      采纳
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        ) : (
          <span className="subtle">
            暂无口癖或排版观察记录；编辑草稿或直贴观察到相关调整后会在这里生成可选建议。
          </span>
        )}
      </PageCard>

      <PageCard>
        <span className="section-label">
          手动收藏的风格示例（{settings.style.examples.length} / 8）
        </span>
        <span className="subtle">
          为保护隐私，喵言绝不会自动保存整句；仅显式收藏的示例会用于本机整理，远端请求绝不发送。
        </span>
        <form className="stack-xs" onSubmit={handleAddExample}>
          <input
            className="input"
            type="text"
            placeholder="口述原话（仅手动填写）"
            value={spoken}
            onChange={(e) => setSpoken(e.target.value)}
          />
          <input
            className="input"
            type="text"
            placeholder="你的改稿（期望输出）"
            value={polished}
            onChange={(e) => setPolished(e.target.value)}
          />
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            {exampleError ? <span className="error-text">{exampleError}</span> : <span />}
            <button type="submit" className="btn btn-accent">
              收藏示例
            </button>
          </div>
        </form>

        {settings.style.examples.length > 0 ? (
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
                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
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
    </div>
  );
}
