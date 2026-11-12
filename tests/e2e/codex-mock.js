// Fake OpenAI Responses API for Codex tests: zero cost, deterministic, no account needed.
// Turn 1: ask to run the command in $MOCK_DIR/cmd with escalated sandbox permissions (so Codex asks
// for approval). Turn 2 (after the tool output): reply "done".
// Usage: node codex-mock.js <port> <dir>
const http = require('http');
const fs = require('fs');
const PORT = +process.argv[2] || 18080;
const DIR = process.argv[3] || __dirname;
const CMD = () => (fs.existsSync(DIR + '/cmd') ? fs.readFileSync(DIR + '/cmd', 'utf8').trim() : 'true');
let n = 0;
http.createServer((req, res) => {
  let body = '';
  req.on('data', c => (body += c));
  req.on('end', () => {
    let j = {};
    try { j = JSON.parse(body || '{}'); } catch { /* not JSON */ }
    if (!req.url.includes('/responses')) { res.writeHead(200, { 'content-type': 'application/json' }); return res.end('{"data":[],"models":[]}'); }
    const tools = (j.tools || []).map(t => t.name || t.type);
    const id = 'resp_' + ++n;
    const last = (j.input || []).slice(-1)[0] || {};
    const answered = last.type === 'function_call_output' || last.type === 'custom_tool_call_output';
    let item;
    if (!answered) {
      const cmd = CMD();
      const args = tools.includes('exec_command')
        ? { cmd, sandbox_permissions: 'require_escalated', justification: 'kiteline test: needs approval' }
        : { command: ['bash', '-lc', cmd] };
      item = { type: 'function_call', id: 'fc_' + n, call_id: 'call_' + n, name: tools.includes('exec_command') ? 'exec_command' : 'shell', arguments: JSON.stringify(args) };
    } else {
      item = { type: 'message', role: 'assistant', id: 'msg_' + n, content: [{ type: 'output_text', text: 'done' }] };
    }
    const ev = (t, o) => res.write(`event: ${t}\ndata: ${JSON.stringify({ type: t, ...o })}\n\n`);
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
    ev('response.created', { response: { id } });
    ev('response.output_item.added', { output_index: 0, item });
    ev('response.output_item.done', { output_index: 0, item });
    ev('response.completed', { response: { id, usage: { input_tokens: 1, input_tokens_details: null, output_tokens: 1, output_tokens_details: null, total_tokens: 2 } } });
    res.end();
  });
}).listen(PORT, '127.0.0.1');
