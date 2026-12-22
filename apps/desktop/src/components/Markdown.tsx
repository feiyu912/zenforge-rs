import { useEffect, useRef, useState, type ReactNode } from 'react';
import { withApiPrefix } from '../api';

type Block =
  | { kind: 'heading'; level: number; text: string }
  | { kind: 'code'; lang: string; code: string }
  | { kind: 'table'; header: string[]; rows: string[][] }
  | { kind: 'list'; ordered: boolean; items: string[] }
  | { kind: 'quote'; text: string }
  | { kind: 'hr' }
  | { kind: 'paragraph'; text: string };

const ARTIFACT_IMG = /!\[([^\]]*)\]\((\/artifacts\/[^\s)]+)\)/g;

function splitRow(line: string): string[] {
  let s = line.trim();
  if (s.startsWith('|')) s = s.slice(1);
  if (s.endsWith('|')) s = s.slice(0, -1);
  return s.split('|').map((c) => c.trim());
}

function parseMarkdown(src: string): Block[] {
  const lines = src.replace(/\r\n?/g, '\n').split('\n');
  const blocks: Block[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    if (!line.trim()) {
      i++;
      continue;
    }

    const fence = line.match(/^(\s*)```\s*([^\s`]*)/);
    if (fence) {
      const pad = fence[1].length;
      const lang = fence[2] || '';
      const body: string[] = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) {
        body.push(lines[i].slice(Math.min(pad, lines[i].length - lines[i].trimStart().length)));
        i++;
      }
      if (i < lines.length) i++;
      blocks.push({ kind: 'code', lang, code: body.join('\n') });
      continue;
    }

    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      blocks.push({ kind: 'heading', level: heading[1].length, text: heading[2].trim() });
      i++;
      continue;
    }

    if (/^\s*(?:[-*_]\s*){3,}$/.test(line)) {
      blocks.push({ kind: 'hr' });
      i++;
      continue;
    }

    if (
      line.includes('|') &&
      i + 1 < lines.length &&
      /^\s*\|?[\s:|-]+\|[\s:|-]*$/.test(lines[i + 1])
    ) {
      const header = splitRow(line);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i].includes('|') && lines[i].trim()) {
        rows.push(splitRow(lines[i]));
        i++;
      }
      blocks.push({ kind: 'table', header, rows });
      continue;
    }

    const ul = line.match(/^\s*[-*+]\s+(.*)$/);
    const ol = line.match(/^\s*\d+[.)]\s+(.*)$/);
    if (ul || ol) {
      const ordered = !ul;
      const items: string[] = [];
      const pattern = ordered ? /^\s*\d+[.)]\s+(.*)$/ : /^\s*[-*+]\s+(.*)$/;
      while (i < lines.length) {
        const direct = lines[i].match(pattern);
        if (direct) {
          items.push(direct[1]);
          i++;
          continue;
        }
        if (lines[i].trim() && !/^\s*(?:[-*+]\s+|\d+[.)]\s+)/.test(lines[i]) && items.length) {
          items[items.length - 1] += ' ' + lines[i].trim();
          i++;
          continue;
        }
        break;
      }
      blocks.push({ kind: 'list', ordered, items });
      continue;
    }

    if (/^\s*>/.test(line)) {
      const body: string[] = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) {
        body.push(lines[i].replace(/^\s*>\s?/, ''));
        i++;
      }
      blocks.push({ kind: 'quote', text: body.join(' ') });
      continue;
    }

    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^\s*(```|#{1,6}\s|>|[-*+]\s|\d+[.)]\s)/.test(lines[i]) &&
      !/^\s*(?:[-*_]\s*){3,}$/.test(lines[i]) &&
      !(lines[i].includes('|') && i + 1 < lines.length && /^\s*\|?[\s:|-]+\|[\s:|-]*$/.test(lines[i + 1]))
    ) {
      para.push(lines[i].trim());
      i++;
    }
    if (para.length === 0) para.push(lines[i++].trim());
    blocks.push({ kind: 'paragraph', text: para.join(' ') });
  }

  return blocks;
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | undefined>(undefined);

  useEffect(() => () => window.clearTimeout(timer.current), []);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = code;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
    }
    setCopied(true);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setCopied(false), 1500);
  };

  return (
    <div className="zf-md-code">
      <div className="zf-md-code-head">
        <span className="zf-md-code-lang">{lang || 'text'}</span>
        <button type="button" className="zf-md-copy" onClick={copy} aria-label="Copy code">
          {copied ? 'Copied' : 'Copy'}
        </button>
      </div>
      <pre>
        <code>{code}</code>
      </pre>
    </div>
  );
}

function renderInline(text: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  const pattern = /!\[([^\]]*)\]\(([^)\s]+)\)|\[([^\]]+)\]\(([^)\s]+)\)|`([^`]+)`|\*\*([^*]+)\*\*|__([^_]+)__|\*([^*\s][^*]*)\*|_([^_\s][^_]*)_|~~([^~]+)~~/g;
  let last = 0;
  let match: RegExpExecArray | null;
  let n = 0;

  while ((match = pattern.exec(text))) {
    if (match.index > last) nodes.push(text.slice(last, match.index));
    const key = `${keyPrefix}-${n++}`;
    const [, imgAlt, imgSrc, linkText, linkHref, code, strongA, strongB, emA, emB, del] = match;

    if (imgAlt !== undefined) {
      const src = /^\/artifacts\//.test(imgSrc) ? withApiPrefix(imgSrc) : undefined;
      nodes.push(
        src ? (
          <img key={key} className="zf-md-img" src={src} alt={imgAlt} />
        ) : (
          <span key={key}>![{imgAlt}]({imgSrc})</span>
        ),
      );
    } else if (linkText !== undefined) {
      const safe = /^(https?:|\/|#)/i.test(linkHref) ? linkHref : undefined;
      nodes.push(
        safe ? (
          <a key={key} href={safe} target="_blank" rel="noreferrer noopener">
            {renderInline(linkText, key)}
          </a>
        ) : (
          <span key={key}>{linkText}</span>
        ),
      );
    } else if (code !== undefined) {
      nodes.push(
        <code key={key} className="zf-md-inline-code">
          {code}
        </code>,
      );
    } else if (strongA !== undefined) {
      nodes.push(<strong key={key}>{renderInline(strongA, key)}</strong>);
    } else if (strongB !== undefined) {
      nodes.push(<strong key={key}>{renderInline(strongB, key)}</strong>);
    } else if (emA !== undefined) {
      nodes.push(<em key={key}>{renderInline(emA, key)}</em>);
    } else if (emB !== undefined) {
      nodes.push(<em key={key}>{renderInline(emB, key)}</em>);
    } else if (del !== undefined) {
      nodes.push(<del key={key}>{renderInline(del, key)}</del>);
    }
    last = pattern.lastIndex;
  }

  if (last < text.length) nodes.push(text.slice(last));
  return nodes;
}

function renderText(text: string, keyPrefix: string): ReactNode {
  if (!ARTIFACT_IMG.test(text)) return renderInline(text, keyPrefix);
  ARTIFACT_IMG.lastIndex = 0;

  const parts: ReactNode[] = [];
  let last = 0;
  let match: RegExpExecArray | null;
  let n = 0;
  while ((match = ARTIFACT_IMG.exec(text))) {
    if (match.index > last) parts.push(renderInline(text.slice(last, match.index), `${keyPrefix}-t${n}`));
    parts.push(
      <img
        key={`${keyPrefix}-img${n++}`}
        className="zf-md-img"
        src={match[2]}
        alt={match[1]}
      />,
    );
    last = ARTIFACT_IMG.lastIndex;
  }
  if (last < text.length) parts.push(renderInline(text.slice(last), `${keyPrefix}-end`));
  return parts;
}

export function Markdown({ content, className }: { content: string; className?: string }) {
  const blocks = parseMarkdown(content ?? '');
  return (
    <div className={className ? `zf-md ${className}` : 'zf-md'}>
      {blocks.map((block, i) => {
        const key = `b${i}`;
        switch (block.kind) {
          case 'heading': {
            const Tag = (`h${Math.min(6, Math.max(1, block.level))}` as 'h1');
            return <Tag key={key} className={`zf-md-h zf-md-h${block.level}`}>{renderText(block.text, key)}</Tag>;
          }
          case 'code':
            return <CodeBlock key={key} lang={block.lang} code={block.code} />;
          case 'table':
            return (
              <div key={key} className="zf-md-table-wrap">
                <table className="zf-md-table">
                  <thead>
                    <tr>
                      {block.header.map((cell, c) => (
                        <th key={c}>{renderText(cell, `${key}-h${c}`)}</th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {block.rows.map((row, r) => (
                      <tr key={r}>
                        {block.header.map((_, c) => (
                          <td key={c}>{renderText(row[c] ?? '', `${key}-r${r}c${c}`)}</td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          case 'list': {
            const Tag = block.ordered ? 'ol' : 'ul';
            return (
              <Tag key={key} className="zf-md-list">
                {block.items.map((item, j) => (
                  <li key={j}>{renderText(item, `${key}-i${j}`)}</li>
                ))}
              </Tag>
            );
          }
          case 'quote':
            return <blockquote key={key} className="zf-md-quote">{renderText(block.text, key)}</blockquote>;
          case 'hr':
            return <hr key={key} className="zf-md-hr" />;
          default:
            return <p key={key} className="zf-md-p">{renderText(block.text, key)}</p>;
        }
      })}
    </div>
  );
}

export default Markdown;
