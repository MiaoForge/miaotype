import { useMemo, useState, type FormEvent } from "react";
import { SegGroup } from "../components/Controls";
import { CloseIcon, SearchIcon } from "../components/Icons";
import { buildGlossaryRows, type GlossaryFilter } from "../lib/glossary";
import type { LearningSummaryDto, SettingsDto } from "../types/settings";

interface GlossaryPageProps {
  settings: SettingsDto;
  learning: LearningSummaryDto;
  onUpdateGlossary: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

export function GlossaryPage({ settings, learning, onUpdateGlossary }: GlossaryPageProps) {
  const [filter, setFilter] = useState<GlossaryFilter>("all");
  const [query, setQuery] = useState("");
  const [target, setTarget] = useState("");
  const [trigger, setTrigger] = useState("");
  const [error, setError] = useState<string | null>(null);

  const totalForFilter = useMemo(
    () => buildGlossaryRows(settings.glossary, filter, "").length,
    [settings.glossary, filter],
  );
  const rows = useMemo(
    () => buildGlossaryRows(settings.glossary, filter, query),
    [settings.glossary, filter, query],
  );

  const pendingCandidates = useMemo(
    () =>
      learning.alias_candidates.filter(
        (c) => settings.glossary.aliases[c.from] !== c.to,
      ),
    [learning.alias_candidates, settings.glossary.aliases],
  );

  const handleAdd = (e: FormEvent) => {
    e.preventDefault();
    const to = target.trim();
    const from = trigger.trim();
    if (!to) return;
    if (from && from === to) {
      setError("听错词与正确词相同，请修改后重试");
      return;
    }
    setError(null);
    onUpdateGlossary((prev) => {
      const nextTerms = prev.glossary.terms.includes(to)
        ? prev.glossary.terms
        : [...prev.glossary.terms, to];
      const nextAliases = { ...prev.glossary.aliases };
      if (from) {
        nextAliases[from] = to;
      }
      return {
        ...prev,
        glossary: { terms: nextTerms, aliases: nextAliases },
      };
    });
    setTarget("");
    setTrigger("");
  };

  return (
    <div className="page fill-height">
      <div className="page-header-row">
        <div>
          <h1 className="page-title" data-tauri-drag-region>个人词表</h1>
          <p className="page-sub">
            {settings.glossary.terms.length} 术语 ·{" "}
            {Object.keys(settings.glossary.aliases).length} 纠错
          </p>
        </div>
        <SegGroup<GlossaryFilter>
          ariaLabel="词表筛选"
          value={filter}
          onChange={setFilter}
          options={[
            { value: "all", label: "全部" },
            { value: "aliases", label: "纠错" },
            { value: "terms", label: "热词" },
          ]}
        />
      </div>

      <form className="dict-toolbar" onSubmit={handleAdd}>
        <div className="search-wrap">
          <SearchIcon size={15} className="search-icon" />
          <input
            className="input search-input"
            type="search"
            placeholder="搜索术语或听错词…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        <div className="dict-add-row">
          <input
            className="input"
            type="text"
            placeholder="正确词"
            value={target}
            onChange={(e) => setTarget(e.target.value)}
          />
          <input
            className="input"
            type="text"
            placeholder="听错词（可选）"
            value={trigger}
            onChange={(e) => setTrigger(e.target.value)}
          />
          <button type="submit" className="btn btn-accent btn-primary-lg">
            + 添加
          </button>
        </div>
        {error ? <span className="error-text">{error}</span> : null}
      </form>

      {pendingCandidates.length > 0 ? (
        <div className="card" style={{ padding: "12px 16px", gap: 8 }}>
          <span className="subtle">
            正在观察的改词候选（累计 2 次自动入表，也可点击立即记住）
          </span>
          <div className="chip-wrap">
            {pendingCandidates.map((cand) => (
              <button
                key={`${cand.from}->${cand.to}`}
                type="button"
                className="learned-chip"
                style={{ cursor: "pointer" }}
                title="点击立即加入个人词表"
                onClick={() =>
                  onUpdateGlossary((prev) => ({
                    ...prev,
                    glossary: {
                      terms: prev.glossary.terms.includes(cand.to)
                        ? prev.glossary.terms
                        : [...prev.glossary.terms, cand.to],
                      aliases: {
                        ...prev.glossary.aliases,
                        [cand.from]: cand.to,
                      },
                    },
                  }))
                }
              >
                <span>
                  + {cand.from} → {cand.to} ({cand.count}/{cand.threshold})
                </span>
              </button>
            ))}
          </div>
        </div>
      ) : null}

      <div className="table-card">
        <div className="table-header">
          <span>目标词</span>
          <span>触发错词</span>
          <span style={{ textAlign: "center" }}>类型</span>
          <span />
        </div>
        <div className="table-scroll">
          {rows.length === 0 ? (
            <div className="empty-hint">
              {totalForFilter === 0
                ? "词表为空 · 在上方填写正确词（可选填听错词）即可添加"
                : "无匹配结果 · 试试其他关键词或清空搜索"}
            </div>
          ) : (
            rows.map((row) =>
              row.kind === "alias" ? (
                <div key={`a:${row.from}`} className="dict-row">
                  <span className="dict-target ellipsis" title={row.to}>
                    {row.to}
                  </span>
                  <span className="dict-trigger-wrap">
                    <span className="dict-trigger-pill ellipsis" title={row.from}>
                      ← {row.from}
                    </span>
                  </span>
                  <span style={{ textAlign: "center" }}>
                    <span className="badge badge-alias">纠错</span>
                  </span>
                  <button
                    type="button"
                    className="icon-remove-btn"
                    title="删除此条纠错规则"
                    aria-label={`删除纠错 ${row.from}`}
                    onClick={() =>
                      onUpdateGlossary((prev) => {
                        const nextAliases = { ...prev.glossary.aliases };
                        delete nextAliases[row.from];
                        return {
                          ...prev,
                          glossary: { ...prev.glossary, aliases: nextAliases },
                        };
                      })
                    }
                  >
                    <CloseIcon size={13} />
                  </button>
                </div>
              ) : (
                <div key={`t:${row.term}`} className="dict-row">
                  <span className="dict-target ellipsis" title={row.term}>
                    {row.term}
                  </span>
                  <span className="dict-dash">—</span>
                  <span style={{ textAlign: "center" }}>
                    <span className="badge badge-term">热词</span>
                  </span>
                  <button
                    type="button"
                    className="icon-remove-btn"
                    title="删除此热词"
                    aria-label={`删除热词 ${row.term}`}
                    onClick={() =>
                      onUpdateGlossary((prev) => ({
                        ...prev,
                        glossary: {
                          ...prev.glossary,
                          terms: prev.glossary.terms.filter((t) => t !== row.term),
                        },
                      }))
                    }
                  >
                    <CloseIcon size={13} />
                  </button>
                </div>
              ),
            )
          )}
        </div>
      </div>

      <div className="dict-footer">
        <span className="subtle">
          {rows.length} / {totalForFilter}
        </span>
      </div>
    </div>
  );
}
