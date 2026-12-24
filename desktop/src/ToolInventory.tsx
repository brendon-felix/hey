import { useEffect, useState } from 'react';
import { api, messageOf, threadPath, type Connection } from './protocol';
import './ToolInventory.css';

interface Inventory {
  permissions: Record<string, string>;
  servers: { name: string; tools: { Ok?: number; Err?: string }; pending?: boolean; deferred?: boolean }[];
}

type Result = { connection: Connection; id: string; data?: Inventory; error?: string };

export function ToolInventory({ connection, id }: { connection: Connection; id: string }) {
  const [result, setResult] = useState<Result>();
  const [revision, retry] = useState(0);
  useEffect(() => {
    let active = true;
    api<Inventory>('GET', threadPath(id, '/tools')).then(data => {
      if (!data || !Array.isArray(data.servers) || !data.permissions || typeof data.permissions !== 'object') throw new Error('The host returned an invalid tool inventory.');
      if (active) setResult({ connection, id, data });
    }).catch(error => { if (active) setResult({ connection, id, error: messageOf(error) }); });
    return () => { active = false; };
  }, [connection, id, revision]);
  const current = result?.connection === connection && result.id === id ? result : undefined;
  if (!current) return <p className="muted" role="status">Loading tools and permissions…</p>;
  if (!current.data) return <div className="form"><p className="error" role="alert">Couldn’t load tools. {current.error}</p><button className="pill" onClick={() => { setResult(undefined); retry(n => n + 1); }}>Retry</button></div>;
  const { servers, permissions } = current.data;
  const rules = Object.entries(permissions).sort(([a], [b]) => a.localeCompare(b));
  return <div className="tool-inventory">
    <p className="muted">MCP connections and configured permissions reported by this host. These controls don’t run or grant access to tools.</p>
    <section aria-label="MCP servers"><h3>MCP servers</h3>
      {servers.length ? <ul>{servers.map(server => <li key={server.name}><strong>{server.name}</strong><span>{server.pending ? 'Connecting…' : server.tools.Err ? 'Unavailable' : `${server.tools.Ok ?? 0} tools${server.deferred ? ' · on demand' : ''}`}</span>{server.tools.Err && !server.pending && <p className="muted">{server.tools.Err}</p>}</li>)}</ul> : <p className="muted">No MCP servers reported.</p>}
    </section>
    <section aria-label="Configured permissions"><h3>Configured permissions</h3>
      {rules.length ? <ul>{rules.map(([name, value]) => <li key={name}><code>{name}</code><span>{({ allow: 'Allowed', confirm: 'Ask first', deny: 'Blocked' } as Record<string, string>)[value] ?? value}</span></li>)}</ul> : <p className="muted">No explicit rules reported.</p>}
    </section>
  </div>;
}
