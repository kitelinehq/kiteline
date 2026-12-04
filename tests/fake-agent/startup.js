// Shared by the fake agents (tests only): what a freshly started agent does before its prompt.
// - FAKE_AGENT_ENV_DIR set: write this process's environment to <dir>/<pid>.json, so tests can check
//   what a new session's agent was started with.
// - A `.fake-agent-ask-trust` file in the folder: first show a numbered "trust this folder?" menu, like
//   Claude Code and Codex do in a folder they haven't seen. `1` / Enter on option 1 → continue; `2` → exit.
'use strict';
const fs = require('fs');
const path = require('path');

function dumpEnv() {
  const dir = process.env.FAKE_AGENT_ENV_DIR;
  if (!dir) return;
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, process.pid + '.json'), JSON.stringify(process.env));
}

/** null when no trust question is pending; else { draw(out), key(c) → 'yes' | 'no' | null }. */
function trustMenu(cwd, prompt) {
  if (!fs.existsSync(path.join(cwd, '.fake-agent-ask-trust'))) return null;
  let at = 0;
  const opts = ['Yes, proceed', 'No, exit'];
  return {
    draw(out) {
      out('\x1b[2J\x1b[H');
      out(' Do you trust the files in this folder?\n\n ' + cwd + '\n\n');
      opts.forEach((o, i) => out((i === at ? ' \x1b[36m' + prompt + ' ' : '   ') + (i + 1) + '. ' + o + '\x1b[0m\n'));
      out('\n Enter to confirm · Esc to exit\n');
    },
    key(buf) {
      if (buf === '1') return 'yes';
      if (buf === '2' || buf === '\x1b' || buf === '\x03') return 'no';
      if (buf === '\x1b[A') at = 0;
      if (buf === '\x1b[B') at = 1;
      if (buf === '\r' || buf === '\n') return at === 0 ? 'yes' : 'no';
      return null;
    },
  };
}

module.exports = { dumpEnv, trustMenu };
