// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

import type { ReactNode } from 'react'
import type { ConfigProps } from './types'
import { fl } from './i18nLabels'
import { FieldAssist } from '../editor/FieldAssist'

function TemplateHint() {
  return (
    <p style={{ fontSize: 11, color: 'var(--muted)', marginTop: -6, lineHeight: 1.6 }}>
      {fl("Templates:")}{' '}
      <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{{input.field}}'}</code>
      {' · '}
      <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{{node_id.field}}'}</code>
      {' · '}
      <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{{credential.name}}'}</code>
    </p>
  )
}

/** Inline highlight of {{...}} tokens in a template string */
function TemplatePreview({ text }: { text: string }) {
  if (!text || !text.includes('{{')) return null
  const parts: ReactNode[] = []
  const re = /\{\{([^}]+)\}\}/g
  let last = 0, m: RegExpExecArray | null
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) parts.push(<span key={last}>{text.slice(last, m.index)}</span>)
    parts.push(
      <code key={m.index} style={{ background: 'rgba(37,99,235,0.10)', color: 'var(--link)', padding: '0 3px', borderRadius: 3, fontSize: 10 }}>
        {'{{'}{m[1]}{'}}'}
      </code>
    )
    last = m.index + m[0].length
  }
  if (last < text.length) parts.push(<span key={last}>{text.slice(last)}</span>)
  return (
    <div style={{
      marginTop: 4, padding: '5px 8px', fontSize: 11, lineHeight: 1.6,
      background: 'var(--canvas-bg)', border: '1px solid var(--border)',
      borderRadius: 4, color: 'var(--muted)', wordBreak: 'break-word',
    }}>
      {parts}
    </div>
  )
}

export function OpenAIConfig({ set, str, num }: ConfigProps) {
  return (
    <>
      <div className="field">
        <label>{fl("Model")} <span style={{ color: 'var(--muted)' }}>{fl("(输入或选择)")}</span></label>
        <input list="openai-models" placeholder="gpt-5.4-mini" value={str('model', 'gpt-5.4-mini')} onChange={(e) => set('model', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
        <datalist id="openai-models">
          <option value="gpt-5.5">{fl("gpt-5.5 (frontier)")}</option>
          <option value="gpt-5.4">{fl("gpt-5.4 (workhorse)")}</option>
          <option value="gpt-5.4-mini">{fl("gpt-5.4-mini (budget)")}</option>
          <option value="gpt-5.4-nano">{fl("gpt-5.4-nano (cheapest)")}</option>
          <option value="gpt-4.1">{fl("gpt-4.1 (long-context)")}</option>
          <option value="gpt-4o-mini">{fl("gpt-4o-mini (legacy)")}</option>
        </datalist>
      </div>
      <div className="field">
        <label>{fl("API Key *")}</label>
        <input
          placeholder="{{credential.openai_key}}"
          value={str('api_key')}
          onChange={(e) => set('api_key', e.target.value)}
        />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Use <code>{'{{credential.openai_key}}'}</code> to reference a stored credential.
        </span>
      </div>
      <div className="field">
        <label>{fl("System Prompt")} <span style={{ color: 'var(--muted)' }}>{fl("(optional)")}</span></label>
        <textarea
          rows={3}
          placeholder="You are a helpful assistant."
          value={str('system_prompt')}
          onChange={(e) => set('system_prompt', e.target.value)}
          style={{ minHeight: 60 }}
        />
      </div>
      <div className="field">
        <label style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>{fl("Prompt Template *")}</span>
          <FieldAssist kind="prompt" onInsert={(v) => set('prompt_template', v)} context={str('system_prompt', '') || undefined} />
        </label>
        <textarea
          rows={4}
          placeholder={'Summarize: {{input.text}}'}
          value={str('prompt_template')}
          onChange={(e) => set('prompt_template', e.target.value)}
          style={{ minHeight: 72 }}
        />
        <TemplatePreview text={str('prompt_template')} />
        {str('prompt_template') && (
          <span style={{ fontSize: 10, color: 'var(--muted)', marginTop: 2 }}>
            ~{Math.ceil(str('prompt_template').length / 4)} tokens (rough estimate)
          </span>
        )}
      </div>
      <TemplateHint />
      <div style={{ display: 'flex', gap: 8 }}>
        <div className="field" style={{ flex: 1 }}>
          <label>{fl("Max Tokens")}</label>
          <input
            type="number" min={64} max={16384}
            value={num('max_tokens', 1024)}
            onChange={(e) => set('max_tokens', Number(e.target.value))}
          />
        </div>
        <div className="field" style={{ flex: 1 }}>
          <label>{fl("Temperature")}</label>
          <input
            type="number" min={0} max={2} step={0.1}
            value={num('temperature', 0.7)}
            onChange={(e) => set('temperature', Number(e.target.value))}
          />
        </div>
      </div>
      <p style={{ fontSize: 12, color: 'var(--muted)', marginTop: 4 }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>
          {'{ "content": "...", "model": "...", "usage": {...} }'}
        </code>
      </p>
    </>
  )
}

export function GeminiConfig({ set, str, num }: ConfigProps) {
  return (
    <>
      <div className="field">
        <label>{fl("Model")} <span style={{ color: 'var(--muted)' }}>{fl("(输入或选择)")}</span></label>
        <input list="gemini-models" placeholder="gemini-2.5-flash" value={str('model', 'gemini-2.5-flash')} onChange={(e) => set('model', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
        <datalist id="gemini-models">
          <option value="gemini-3.5-flash">{fl("gemini-3.5-flash (newest)")}</option>
          <option value="gemini-2.5-pro">{fl("gemini-2.5-pro (balanced, 1M)")}</option>
          <option value="gemini-2.5-flash">{fl("gemini-2.5-flash (fast)")}</option>
          <option value="gemini-3.1-flash-lite">{fl("gemini-3.1-flash-lite (cheapest)")}</option>
        </datalist>
      </div>
      <div className="field">
        <label>{fl("API Key *")}</label>
        <input
          placeholder="{{credential.gemini_key}}"
          value={str('api_key')}
          onChange={(e) => set('api_key', e.target.value)}
        />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Use <code>{'{{credential.gemini_key}}'}</code> to reference a stored credential.
        </span>
      </div>
      <div className="field">
        <label>{fl("System Instruction")} <span style={{ color: 'var(--muted)' }}>{fl("(optional)")}</span></label>
        <textarea
          rows={3}
          placeholder="You are a helpful assistant."
          value={str('system_prompt')}
          onChange={(e) => set('system_prompt', e.target.value)}
          style={{ minHeight: 60 }}
        />
      </div>
      <div className="field">
        <label style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>{fl("Prompt Template *")}</span>
          <FieldAssist kind="prompt" onInsert={(v) => set('prompt_template', v)} context={str('system_prompt', '') || undefined} />
        </label>
        <textarea
          rows={4}
          placeholder={'Summarize: {{input.text}}'}
          value={str('prompt_template')}
          onChange={(e) => set('prompt_template', e.target.value)}
          style={{ minHeight: 72 }}
        />
        <TemplatePreview text={str('prompt_template')} />
        {str('prompt_template') && (
          <span style={{ fontSize: 10, color: 'var(--muted)', marginTop: 2 }}>
            ~{Math.ceil(str('prompt_template').length / 4)} tokens (rough estimate)
          </span>
        )}
      </div>
      <TemplateHint />
      <div style={{ display: 'flex', gap: 8 }}>
        <div className="field" style={{ flex: 1 }}>
          <label>{fl("Max Tokens")}</label>
          <input
            type="number" min={64} max={32768}
            value={num('max_tokens', 1024)}
            onChange={(e) => set('max_tokens', Number(e.target.value))}
          />
        </div>
        <div className="field" style={{ flex: 1 }}>
          <label>{fl("Temperature")}</label>
          <input
            type="number" min={0} max={2} step={0.1}
            value={num('temperature', 0.7)}
            onChange={(e) => set('temperature', Number(e.target.value))}
          />
        </div>
      </div>
      <p style={{ fontSize: 12, color: 'var(--muted)', marginTop: 4 }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>
          {'{ "content": "...", "model": "...", "usage": {...} }'}
        </code>
      </p>
    </>
  )
}

export function ClaudeConfig({ set, str, num }: ConfigProps) {
  return (
    <>
      <div className="field">
        <label>{fl("Model")}</label>
        <select value={str('model', 'claude-sonnet-4-6')} onChange={(e) => set('model', e.target.value)}>
          <option value="claude-sonnet-4-6">{fl("claude-sonnet-4-6 (balanced)")}</option>
          <option value="claude-opus-4-8">{fl("claude-opus-4-8 (powerful)")}</option>
          <option value="claude-haiku-4-5-20251001">{fl("claude-haiku-4-5 (fast)")}</option>
        </select>
      </div>
      <div className="field">
        <label>{fl("API Key *")}</label>
        <input
          placeholder="{{credential.anthropic_key}}"
          value={str('api_key')}
          onChange={(e) => set('api_key', e.target.value)}
        />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Use <code>{'{{credential.anthropic_key}}'}</code> to reference a stored credential.
        </span>
      </div>
      <div className="field">
        <label>{fl("System Prompt")} <span style={{ color: 'var(--muted)' }}>{fl("(optional)")}</span></label>
        <textarea
          rows={3}
          placeholder="You are a helpful assistant."
          value={str('system_prompt')}
          onChange={(e) => set('system_prompt', e.target.value)}
          style={{ minHeight: 60 }}
        />
      </div>
      <div className="field">
        <label style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>{fl("Prompt Template *")}</span>
          <FieldAssist kind="prompt" onInsert={(v) => set('prompt_template', v)} context={str('system_prompt', '') || undefined} />
        </label>
        <textarea
          rows={4}
          placeholder={'Analyze: {{input.text}}'}
          value={str('prompt_template')}
          onChange={(e) => set('prompt_template', e.target.value)}
          style={{ minHeight: 72 }}
        />
        <TemplatePreview text={str('prompt_template')} />
        {str('prompt_template') && (
          <span style={{ fontSize: 10, color: 'var(--muted)', marginTop: 2 }}>
            ~{Math.ceil(str('prompt_template').length / 4)} tokens (rough estimate)
          </span>
        )}
      </div>
      <TemplateHint />
      <div className="field">
        <label>{fl("Max Tokens")}</label>
        <input
          type="number" min={64} max={8192}
          value={num('max_tokens', 1024)}
          onChange={(e) => set('max_tokens', Number(e.target.value))}
        />
      </div>
      <p style={{ fontSize: 12, color: 'var(--muted)', marginTop: 4 }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>
          {'{ "content": "...", "model": "...", "usage": {...} }'}
        </code>
      </p>
    </>
  )
}

export function DatabaseConfig({ config, set, str }: ConfigProps) {
  const paramsRaw =
    typeof config.params === 'string'
      ? config.params
      : Array.isArray(config.params)
        ? JSON.stringify(config.params, null, 2)
        : ''
  const handleParamsChange = (raw: string) => {
    const trimmed = raw.trim()
    if (!trimmed) {
      set('params', undefined)
      return
    }
    try {
      const parsed = JSON.parse(trimmed)
      if (Array.isArray(parsed)) {
        set('params', parsed)
        return
      }
    } catch {
      // Keep raw string while the user is editing or passing a {{...}} template.
    }
    set('params', raw)
  }

  return (
    <>
      <div className="field">
        <label>{fl("Connection URL *")}</label>
        <input
          placeholder="{{credential.db_url}}"
          value={str('url')}
          onChange={(e) => set('url', e.target.value)}
        />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          PostgreSQL URL, e.g. <code>postgresql://user:pass@host/db</code>.
          Use <code>{'{{credential.db_url}}'}</code> for secure storage.
        </span>
      </div>
      <div className="field">
        <label>{fl("SQL Query *")}</label>
        <textarea
          rows={5}
          placeholder={'SELECT id, name, score\nFROM leads\nWHERE status = $1\nLIMIT $2'}
          value={str('query')}
          onChange={(e) => set('query', e.target.value)}
          style={{ fontFamily: 'monospace', fontSize: 12 }}
        />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Use <code>$1, $2</code> placeholders and bind values in <code>params</code> (raw <code>{'{{...}}'}</code> SQL interpolation is rejected). SELECT/RETURNING returns <code>rows[]</code>; DML returns <code>rows_affected</code>.
        </span>
      </div>
      <div className="field">
        <label>{fl("Query Parameters (JSON array)")}</label>
        <textarea
          rows={3}
          placeholder={'["{{input.status}}", 100]'}
          value={paramsRaw}
          onChange={(e) => handleParamsChange(e.target.value)}
          style={{ fontFamily: 'monospace', fontSize: 12 }}
        />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Bound positionally to <code>$1, $2, ...</code>. Template expressions like <code>{'{{input.id}}'}</code> are resolved inside parameter elements.
        </span>
      </div>
      <TemplateHint />
      <p style={{ fontSize: 12, color: 'var(--muted)', marginTop: 4 }}>
        {fl("SELECT →")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ "rows": [...], "count": N }'}</code>
        <br />
        {fl("DML →")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ "rows_affected": N }'}</code>
      </p>
    </>
  )
}

export function GraphQLConfig({ set, str }: ConfigProps) {
  return (
    <>
      <div className="field">
        <label>{fl("Endpoint URL *")}</label>
        <input
          placeholder="https://api.example.com/graphql"
          value={str('url')}
          onChange={(e) => set('url', e.target.value)}
        />
      </div>
      <div className="field">
        <label>{fl("Query / Mutation *")}</label>
        <textarea
          rows={6}
          placeholder={'query GetUser($id: ID!) {\n  user(id: $id) {\n    name\n    email\n  }\n}'}
          value={str('query')}
          onChange={(e) => set('query', e.target.value)}
          style={{ fontFamily: 'monospace', fontSize: 12 }}
        />
      </div>
      <div className="field">
        <label>Variables <span style={{ color: 'var(--muted)' }}>(JSON, supports {'{{}}'} templates)</span></label>
        <textarea
          rows={3}
          placeholder={'{ "id": "{{input.user_id}}" }'}
          value={str('variables')}
          onChange={(e) => set('variables', e.target.value)}
          style={{ fontFamily: 'monospace', fontSize: 12 }}
        />
      </div>
      <div className="field">
        <label>{fl("Bearer token")} <span style={{ color: 'var(--muted)' }}>{fl("(optional)")}</span></label>
        <input
          placeholder="{{credential.graphql_token}}"
          value={str('bearer_token')}
          onChange={(e) => set('bearer_token', e.target.value)}
        />
      </div>
      <TemplateHint />
      <p style={{ fontSize: 12, color: 'var(--muted)', marginTop: 4 }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>
          {'{ "data": {...} }'}
        </code> {fl("or fails on GraphQL errors.")}
      </p>
    </>
  )
}

export function MistralConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'chat')
  const OPERATIONS = ['chat', 'embeddings', 'list_models']
  const MODELS = ['mistral-small-latest', 'mistral-medium-latest', 'mistral-large-latest', 'mistral-embed', 'open-mistral-7b', 'open-mixtral-8x7b']
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {operation === 'chat' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <select value={str('model', 'mistral-small-latest')} onChange={(e) => set('model', e.target.value)}>
              {MODELS.filter(m => m !== 'mistral-embed').map((m) => <option key={m} value={m}>{m}</option>)}
            </select>
          </div>
          <div className="field">
            <label>{fl("Prompt (or use Messages JSON)")}</label>
            <textarea rows={3} placeholder="{{input.prompt}}" value={str('prompt', '')} onChange={(e) => set('prompt', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Temperature")}</label>
            <input type="number" min={0} max={2} step={0.1} placeholder="0.7" value={(config['temperature'] as number | undefined) ?? ''} onChange={(e) => set('temperature', e.target.value ? parseFloat(e.target.value) : undefined)} />
          </div>
          <div className="field">
            <label>{fl("Max Tokens")}</label>
            <input type="number" min={1} placeholder="1024" value={(config['max_tokens'] as number | undefined) ?? ''} onChange={(e) => set('max_tokens', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
        </>
      )}
      {operation === 'embeddings' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <select value={str('model', 'mistral-embed')} onChange={(e) => set('model', e.target.value)}>
              <option value="mistral-embed">{fl("mistral-embed")}</option>
            </select>
          </div>
          <div className="field">
            <label>{fl("Input (string or array)")}</label>
            <textarea rows={2} placeholder='"{{input.text}}"' value={str('input', '')} onChange={(e) => set('input', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
        </>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function PerplexityConfig({ config, set, str }: ConfigProps) {
  const MODELS = [
    'llama-3.1-sonar-small-128k-online',
    'llama-3.1-sonar-large-128k-online',
    'llama-3.1-sonar-huge-128k-online',
    'llama-3.1-sonar-small-128k-chat',
    'llama-3.1-sonar-large-128k-chat',
  ]
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" placeholder="pplx-…" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Model")}</label>
        <select value={str('model', 'llama-3.1-sonar-small-128k-online')} onChange={(e) => set('model', e.target.value)}>
          {MODELS.map((m) => <option key={m} value={m}>{m}</option>)}
        </select>
      </div>
      <div className="field">
        <label>{fl("Prompt")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <textarea rows={3} placeholder="{{input.question}}" value={str('prompt', '')} onChange={(e) => set('prompt', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Temperature")}</label>
        <input type="number" min={0} max={2} step={0.1} placeholder="0.2" value={(config['temperature'] as number | undefined) ?? ''} onChange={(e) => set('temperature', e.target.value ? parseFloat(e.target.value) : undefined)} />
      </div>
      <div className="field">
        <label>{fl("Max Tokens")}</label>
        <input type="number" min={1} placeholder="1024" value={(config['max_tokens'] as number | undefined) ?? ''} onChange={(e) => set('max_tokens', e.target.value ? parseInt(e.target.value) : undefined)} />
      </div>
      <div className="field" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <input type="checkbox" id="pplx-citations" checked={!!config.return_citations} onChange={(e) => set('return_citations', e.target.checked)} />
        <label htmlFor="pplx-citations" style={{ margin: 0 }}>{fl("Return Citations")}</label>
      </div>
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Online models perform real-time web search. Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function CohereConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'chat')
  const OPERATIONS = ['chat', 'embed', 'classify', 'rerank']
  const EMBED_MODELS = ['embed-english-v3.0', 'embed-multilingual-v3.0', 'embed-english-light-v3.0']
  const RERANK_MODELS = ['rerank-english-v3.0', 'rerank-multilingual-v3.0']
  const CHAT_MODELS = ['command-r-plus', 'command-r', 'command', 'command-light']
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {operation === 'chat' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <select value={str('model', 'command-r-plus')} onChange={(e) => set('model', e.target.value)}>
              {CHAT_MODELS.map((m) => <option key={m} value={m}>{m}</option>)}
            </select>
          </div>
          <div className="field">
            <label>{fl("Message")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={3} placeholder="{{input.message}}" value={str('message', '')} onChange={(e) => set('message', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Temperature")}</label>
            <input type="number" min={0} max={1} step={0.1} value={(config['temperature'] as number | undefined) ?? ''} onChange={(e) => set('temperature', e.target.value ? parseFloat(e.target.value) : undefined)} />
          </div>
        </>
      )}
      {operation === 'embed' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <select value={str('model', 'embed-english-v3.0')} onChange={(e) => set('model', e.target.value)}>
              {EMBED_MODELS.map((m) => <option key={m} value={m}>{m}</option>)}
            </select>
          </div>
          <div className="field">
            <label>{fl("Texts (JSON array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={2} placeholder='["{{input.text}}"]' value={typeof config.texts === 'object' ? JSON.stringify(config.texts) : str('texts', '')} onChange={(e) => { try { set('texts', JSON.parse(e.target.value)) } catch { set('texts', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Input Type")}</label>
            <select value={str('input_type', 'search_document')} onChange={(e) => set('input_type', e.target.value)}>
              {['search_document','search_query','classification','clustering'].map((t) => <option key={t} value={t}>{t}</option>)}
            </select>
          </div>
        </>
      )}
      {operation === 'rerank' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <select value={str('model', 'rerank-english-v3.0')} onChange={(e) => set('model', e.target.value)}>
              {RERANK_MODELS.map((m) => <option key={m} value={m}>{m}</option>)}
            </select>
          </div>
          <div className="field">
            <label>{fl("Query")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <input placeholder="{{input.query}}" value={str('query', '')} onChange={(e) => set('query', e.target.value)} />
          </div>
          <div className="field">
            <label>{fl("Documents (JSON array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={3} placeholder='["doc1","doc2"]' value={typeof config.documents === 'object' ? JSON.stringify(config.documents) : str('documents', '')} onChange={(e) => { try { set('documents', JSON.parse(e.target.value)) } catch { set('documents', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
        </>
      )}
      {operation === 'classify' && (
        <>
          <div className="field">
            <label>{fl("Inputs (JSON array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={2} placeholder='["text to classify"]' value={typeof config.inputs === 'object' ? JSON.stringify(config.inputs) : str('inputs', '')} onChange={(e) => { try { set('inputs', JSON.parse(e.target.value)) } catch { set('inputs', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Examples (JSON array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={3} placeholder='[{"text":"pos example","label":"positive"}]' value={typeof config.examples === 'object' ? JSON.stringify(config.examples) : str('examples', '')} onChange={(e) => { try { set('examples', JSON.parse(e.target.value)) } catch { set('examples', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
        </>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function ReplicateConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'run')
  const OPERATIONS = ['run', 'create_prediction', 'get_prediction', 'list_models']
  return (
    <>
      <div className="field">
        <label>{fl("API Token")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" placeholder="r8_…" value={str('api_token', '')} onChange={(e) => set('api_token', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {['run', 'create_prediction'].includes(operation) && (
        <>
          <div className="field">
            <label>{fl("Model Version")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <input placeholder="abc123… (version hash)" value={str('version', '')} onChange={(e) => set('version', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Input (JSON)")}</label>
            <textarea rows={3} placeholder='{"prompt": "{{input.prompt}}"}' value={typeof config.input === 'object' ? JSON.stringify(config.input, null, 2) : str('input', '')} onChange={(e) => { try { set('input', JSON.parse(e.target.value)) } catch { set('input', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
        </>
      )}
      {operation === 'get_prediction' && (
        <div className="field">
          <label>{fl("Prediction ID")} <span style={{ color: 'var(--danger)' }}>*</span></label>
          <input placeholder="{{input.prediction_id}}" value={str('prediction_id', '')} onChange={(e) => set('prediction_id', e.target.value)} />
        </div>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Calls the Replicate REST API. Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function GroqConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'chat')
  const OPERATIONS = ['chat', 'models']
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" placeholder="gsk_…" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {operation === 'chat' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <input placeholder="llama3-8b-8192" value={str('model', '')} onChange={(e) => set('model', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Messages (JSON array)")}</label>
            <textarea rows={4} placeholder='[{"role":"user","content":"Hello"}]' value={typeof config.messages === 'object' ? JSON.stringify(config.messages, null, 2) : str('messages', '')} onChange={(e) => { try { set('messages', JSON.parse(e.target.value)) } catch { set('messages', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Temperature")}</label>
            <input type="number" min={0} max={2} step={0.1} placeholder="1.0" value={(config['temperature'] as number | undefined) ?? ''} onChange={(e) => set('temperature', e.target.value ? parseFloat(e.target.value) : undefined)} />
          </div>
          <div className="field">
            <label>{fl("Max Tokens")}</label>
            <input type="number" min={1} placeholder="1024" value={(config['max_tokens'] as number | undefined) ?? ''} onChange={(e) => set('max_tokens', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
        </>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Ultra-fast LLM inference. Models: llama3-8b-8192, llama3-70b-8192, mixtral-8x7b-32768, gemma-7b-it. Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function OpenrouterConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'chat')
  const OPERATIONS = ['chat', 'models']
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" placeholder="sk-or-…" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {operation === 'chat' && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <input placeholder="openai/gpt-4o" value={str('model', '')} onChange={(e) => set('model', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Messages (JSON array)")}</label>
            <textarea rows={4} placeholder='[{"role":"user","content":"Hello"}]' value={typeof config.messages === 'object' ? JSON.stringify(config.messages, null, 2) : str('messages', '')} onChange={(e) => { try { set('messages', JSON.parse(e.target.value)) } catch { set('messages', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Temperature")}</label>
            <input type="number" min={0} max={2} step={0.1} placeholder="1.0" value={(config['temperature'] as number | undefined) ?? ''} onChange={(e) => set('temperature', e.target.value ? parseFloat(e.target.value) : undefined)} />
          </div>
          <div className="field">
            <label>{fl("Max Tokens")}</label>
            <input type="number" min={1} placeholder="1024" value={(config['max_tokens'] as number | undefined) ?? ''} onChange={(e) => set('max_tokens', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
        </>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Access 100+ models from OpenAI, Anthropic, Meta, Mistral, and more. Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function TogetheraiConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'chat')
  const OPERATIONS = ['chat', 'completions', 'embeddings']
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      <div className="field">
        <label>{fl("Model")}</label>
        <input placeholder="meta-llama/Llama-3.2-11B-Vision-Instruct-Turbo" value={str('model', '')} onChange={(e) => set('model', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      {['chat', 'completions'].includes(operation) && (
        <>
          <div className="field">
            <label>Prompt {operation === 'chat' ? '(or Messages JSON)' : ''}</label>
            <textarea rows={3} placeholder="{{input.prompt}}" value={str('prompt', '')} onChange={(e) => set('prompt', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Temperature")}</label>
            <input type="number" min={0} max={2} step={0.1} placeholder="0.7" value={(config['temperature'] as number | undefined) ?? ''} onChange={(e) => set('temperature', e.target.value ? parseFloat(e.target.value) : undefined)} />
          </div>
          <div className="field">
            <label>{fl("Max Tokens")}</label>
            <input type="number" min={1} placeholder="512" value={(config['max_tokens'] as number | undefined) ?? ''} onChange={(e) => set('max_tokens', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
        </>
      )}
      {operation === 'embeddings' && (
        <div className="field">
          <label>{fl("Input")}</label>
          <input placeholder="{{input.text}}" value={str('input', '')} onChange={(e) => set('input', e.target.value)} />
        </div>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Runs open-source LLMs. Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function HuggingfaceConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'inference')
  const OPERATIONS = ['inference', 'model_info', 'list_models']
  return (
    <>
      <div className="field">
        <label>{fl("API Token")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" placeholder="hf_…" value={str('api_token', '')} onChange={(e) => set('api_token', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Model")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input placeholder="facebook/bart-large-cnn" value={str('model', '')} onChange={(e) => set('model', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {operation === 'inference' && (
        <>
          <div className="field">
            <label>{fl("Inputs")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={3} placeholder='"{{input.text}}" or {"question":"…","context":"…"}' value={str('inputs', '')} onChange={(e) => { try { set('inputs', JSON.parse(e.target.value)) } catch { set('inputs', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Parameters (JSON)")}</label>
            <textarea rows={2} placeholder='{"max_length":100}' value={typeof config.parameters === 'object' ? JSON.stringify(config.parameters) : str('parameters', '')} onChange={(e) => { try { set('parameters', JSON.parse(e.target.value)) } catch { set('parameters', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
        </>
      )}
      {operation === 'list_models' && (
        <>
          <div className="field">
            <label>{fl("Search")}</label>
            <input placeholder="text-classification" value={str('search', '')} onChange={(e) => set('search', e.target.value)} />
          </div>
          <div className="field">
            <label>{fl("Limit")}</label>
            <input type="number" min={1} max={100} placeholder="20" value={(config['limit'] as number | undefined) ?? ''} onChange={(e) => set('limit', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
        </>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        Supports any model on the Hub: summarization, classification, Q&amp;A, image, etc. Returns <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function PineconeConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'query')
  const OPERATIONS = ['query', 'upsert', 'delete', 'fetch']
  return (
    <>
      <div className="field">
        <label>{fl("API Key")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input type="password" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Index Host")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input placeholder="https://my-index-abc.svc.pinecone.io" value={str('index_host', '')} onChange={(e) => set('index_host', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      <div className="field">
        <label>{fl("Namespace")}</label>
        <input placeholder="(optional)" value={str('namespace', '')} onChange={(e) => set('namespace', e.target.value)} />
      </div>
      {operation === 'query' && (
        <>
          <div className="field">
            <label>{fl("Vector (JSON float array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
            <textarea rows={2} placeholder="[0.1, 0.2, 0.3, …]" value={typeof config.vector === 'object' ? JSON.stringify(config.vector) : str('vector', '')} onChange={(e) => { try { set('vector', JSON.parse(e.target.value)) } catch { set('vector', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Top K")}</label>
            <input type="number" min={1} max={10000} placeholder="10" value={(config['top_k'] as number | undefined) ?? ''} onChange={(e) => set('top_k', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
          <div className="field" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <input type="checkbox" id="pc-meta" checked={!!config.include_metadata} onChange={(e) => set('include_metadata', e.target.checked)} />
            <label htmlFor="pc-meta" style={{ margin: 0 }}>{fl("Include Metadata")}</label>
          </div>
        </>
      )}
      {operation === 'upsert' && (
        <div className="field">
          <label>{fl("Vectors (JSON array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
          <textarea rows={4} placeholder='[{"id":"v1","values":[0.1,0.2],"metadata":{"text":"hello"}}]' value={typeof config.vectors === 'object' ? JSON.stringify(config.vectors, null, 2) : str('vectors', '')} onChange={(e) => { try { set('vectors', JSON.parse(e.target.value)) } catch { set('vectors', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
        </div>
      )}
      {['delete', 'fetch'].includes(operation) && (
        <div className="field">
          <label>{fl("IDs (JSON array)")} <span style={{ color: 'var(--danger)' }}>*</span></label>
          <textarea rows={2} placeholder='["id1","id2"]' value={typeof config.ids === 'object' ? JSON.stringify(config.ids) : str('ids', '')} onChange={(e) => { try { set('ids', JSON.parse(e.target.value)) } catch { set('ids', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
        </div>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function QdrantConfig({ config, set, str }: ConfigProps) {
  const operation = str('operation', 'search')
  const OPERATIONS = ['search', 'upsert', 'delete', 'get_collection', 'create_collection']
  return (
    <>
      <div className="field">
        <label>{fl("Server URL")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input placeholder="https://your-cluster.qdrant.io" value={str('url', '')} onChange={(e) => set('url', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("API Key")}</label>
        <input type="password" value={str('api_key', '')} onChange={(e) => set('api_key', e.target.value)} style={{ fontFamily: 'monospace', fontSize: 12 }} />
      </div>
      <div className="field">
        <label>{fl("Collection")} <span style={{ color: 'var(--danger)' }}>*</span></label>
        <input placeholder="my_collection" value={str('collection', '')} onChange={(e) => set('collection', e.target.value)} />
      </div>
      <div className="field">
        <label>{fl("Operation")}</label>
        <select value={operation} onChange={(e) => set('operation', e.target.value)}>
          {OPERATIONS.map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
      </div>
      {operation === 'search' && (
        <>
          <div className="field">
            <label>{fl("Query Vector (JSON array)")}</label>
            <textarea rows={2} placeholder="[0.1, 0.2, 0.3, …]" value={typeof config.vector === 'object' ? JSON.stringify(config.vector) : str('vector', '')} onChange={(e) => { try { set('vector', JSON.parse(e.target.value)) } catch { set('vector', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
          </div>
          <div className="field">
            <label>{fl("Top K")}</label>
            <input type="number" min={1} max={100} placeholder="10" value={(config['top'] as number | undefined) ?? ''} onChange={(e) => set('top', e.target.value ? parseInt(e.target.value) : undefined)} />
          </div>
        </>
      )}
      {operation === 'upsert' && (
        <div className="field">
          <label>{fl("Points (JSON array)")}</label>
          <textarea rows={4} placeholder='[{"id":1,"vector":[0.1,0.2],"payload":{"text":"…"}}]' value={typeof config.points === 'object' ? JSON.stringify(config.points, null, 2) : str('points', '')} onChange={(e) => { try { set('points', JSON.parse(e.target.value)) } catch { set('points', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
        </div>
      )}
      {operation === 'delete' && (
        <div className="field">
          <label>{fl("Point IDs (JSON array)")}</label>
          <textarea rows={2} placeholder='[1, 2, 3]' value={typeof config.ids === 'object' ? JSON.stringify(config.ids) : str('ids', '')} onChange={(e) => { try { set('ids', JSON.parse(e.target.value)) } catch { set('ids', e.target.value) } }} style={{ fontFamily: 'monospace', fontSize: 12 }} />
        </div>
      )}
      {operation === 'create_collection' && (
        <div className="field">
          <label>{fl("Vector Size")}</label>
          <input type="number" min={1} placeholder="1536" value={(config['vector_size'] as number | undefined) ?? ''} onChange={(e) => set('vector_size', e.target.value ? parseInt(e.target.value) : undefined)} />
        </div>
      )}
      <p style={{ fontSize: 11, color: 'var(--muted)', margin: '8px 0 0' }}>
        {fl("High-performance vector similarity search. Returns")} <code style={{ background: 'var(--panel)', padding: '1px 4px', borderRadius: 3 }}>{'{ status, body }'}</code>
      </p>
    </>
  )
}

export function RagConfig({ config, set, str, num }: ConfigProps) {
  return (
    <>
      <div className="field">
        <label>{fl("Knowledge Base *")}</label>
        <input placeholder="my-kb" value={str('kb')} onChange={(e) => set('kb', e.target.value)} />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          {fl("Knowledge base to search (populated via the RAG ingest API).")}
        </span>
      </div>
      <div className="field">
        <label>{fl("Query *")}</label>
        <input placeholder="{{input.question}}" value={str('query')} onChange={(e) => set('query', e.target.value)} />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Supports {'{{...}}'} templates. Embedded and matched against the KB.
        </span>
      </div>
      <div className="field">
        <label>{fl("Top K")}</label>
        <input type="number" min={1} max={50} value={num('top_k', 4)} onChange={(e) => set('top_k', e.target.value ? parseInt(e.target.value) : 4)} />
      </div>
      <div className="field">
        <label>{fl("Retrieval mode")}</label>
        <select value={str('mode', 'vector')} onChange={(e) => set('mode', e.target.value === 'vector' ? undefined : e.target.value)}>
          <option value="vector">{fl("vector (semantic)")}</option>
          <option value="hybrid">{fl("hybrid (semantic + keyword)")}</option>
        </select>
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          {fl("Hybrid fuses vector and full-text ranking — better for exact codes/identifiers.")}
        </span>
      </div>
      <div className="field">
        <label style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <input type="checkbox" checked={Boolean(config['rerank'])} onChange={(e) => set('rerank', e.target.checked || undefined)} />
          Rerank results (cross-encoder)
        </label>
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          {fl("Reorders a larger candidate pool for precision. Uses RERANK_BASE_URL if set, else a local fallback.")}
        </span>
      </div>
      <div className="field">
        <label style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <input type="checkbox" checked={Boolean(config['generate'])} onChange={(e) => set('generate', e.target.checked || undefined)} />
          {fl("Generate an answer (end-to-end RAG)")}
        </label>
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          {fl("Retrieve, then have an LLM answer from the chunks. Output becomes {answer, sources, usage} — streams live when the run is watched.")}
        </span>
      </div>
      {Boolean(config['generate']) && (
        <>
          <div className="field">
            <label>{fl("Model")}</label>
            <input placeholder="claude-sonnet-4-6" value={str('model')} onChange={(e) => set('model', e.target.value)} />
          </div>
          <div className="field">
            <label>{fl("System prompt")}</label>
            <textarea rows={2} value={str('system_prompt')} onChange={(e) => set('system_prompt', e.target.value)} placeholder={fl("Answer using only the provided context…")} />
          </div>
          <div className="field">
            <label>{fl("Max tokens")}</label>
            <input type="number" min={1} value={num('max_tokens', 1024)} onChange={(e) => set('max_tokens', e.target.value ? parseInt(e.target.value) : 1024)} />
          </div>
          <div className="field">
            <label>{fl("API key")}</label>
            <input value={str('api_key')} onChange={(e) => set('api_key', e.target.value)} placeholder="{{credential.openai}}" />
          </div>
          <div className="field">
            <label>{fl("Base URL (OpenAI-compatible, optional)")}</label>
            <input value={str('base_url')} onChange={(e) => set('base_url', e.target.value)} placeholder="https://…/v1/chat/completions" />
          </div>
        </>
      )}
      <div className="field">
        <label>{fl("Tenant ID")}</label>
        <input placeholder="tenant-1" value={str('tenant_id')} onChange={(e) => set('tenant_id', e.target.value)} />
      </div>
    </>
  )
}

export function RagIngestConfig({ set, str, num }: ConfigProps) {
  return (
    <>
      <div className="field">
        <label>{fl("Knowledge Base *")}</label>
        <input placeholder="my-kb" value={str('kb')} onChange={(e) => set('kb', e.target.value)} />
      </div>
      <div className="field">
        <label>{fl("Document ID *")}</label>
        <input placeholder="{{input.id}}" value={str('doc_id')} onChange={(e) => set('doc_id', e.target.value)} />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>
          Re-ingesting the same Document ID replaces it. Supports {'{{...}}'} templates.
        </span>
      </div>
      <div className="field">
        <label>{fl("Text *")}</label>
        <textarea rows={5} placeholder="{{input.content}}" value={str('text')} onChange={(e) => set('text', e.target.value)} />
        <span style={{ fontSize: 11, color: 'var(--muted)' }}>Document text to chunk + embed. Supports {'{{...}}'} templates.</span>
      </div>
      <div className="field" style={{ display: 'flex', gap: 8 }}>
        <div style={{ flex: 1 }}>
          <label>{fl("Chunk size")}</label>
          <input type="number" min={50} max={8000} value={num('chunk_size', 1000)} onChange={(e) => set('chunk_size', e.target.value ? parseInt(e.target.value) : 1000)} />
        </div>
        <div style={{ flex: 1 }}>
          <label>{fl("Overlap")}</label>
          <input type="number" min={0} max={2000} value={num('overlap', 150)} onChange={(e) => set('overlap', e.target.value ? parseInt(e.target.value) : 150)} />
        </div>
      </div>
      <div className="field">
        <label>{fl("Tenant ID")}</label>
        <input placeholder="tenant-1" value={str('tenant_id')} onChange={(e) => set('tenant_id', e.target.value)} />
      </div>
    </>
  )
}
