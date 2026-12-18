function scene(id, html) {
  document.getElementById(id).innerHTML = html;
}
scene('hook', `
  ${brand}
  <div class="limit panel">
    <div class="row spread">Bob’s 5-hour limit<span class="mono">Limit reached</span></div>
    <div class="meter"><i></i></div>
  </div>
  <div class="fan">
    ${arcs(['M500 245C660 245 670 112 862 112','M500 245H862','M500 245C660 245 670 378 862 378'],'0 0 1300 490')}
    <div class="node panel stack">Shared capacity<span class="sub">One route per provider</span></div>
    <div class="providers">${['Claude Code','Codex','Antigravity'].map(name =>
      `<div class="provider row panel"><i></i>${name}<b>Ready</b></div>`).join('')}</div>
  </div>`);
motion('#hook .mark',0,1.25,[{transform:'rotate(-168deg) scale(.58)'},{transform:'none'}]);
rise('.limit',.38);
motion('.limit i',.66,2.65,[{transform:'scaleX(.22)',background:'#9bb3ff'},{transform:'scaleX(1)',background:'#ff9a80'}],{easing:'cubic-bezier(.38,0,.4,1)'});
rise('.limit .mono',3.08);
leave('.limit',4.07);
motion('#hook .brand',4.16,.94,[{transform:'none'},{transform:'translateY(-84px) scale(.82)'}]);
rise('.fan .node',4.48);
rise('.fan svg',4.78);
traffic('.fan',4.8,6);
motion('.provider',5.17,.95,[{opacity:0,transform:'translate(-270px,0) scale(.72)'},{opacity:1,transform:'none'}],{},.66);
rise('.provider b',5.93,.66);
leave('#hook',10.38);

pairAt(10.8,12.6);
leave('#circle',23.28);

const line = arcs(['M0 8H276'],'0 0 276 16');
const server = icon('M3 3h18v7H3zM3 14h18v7H3zM7 6.5h1M7 17.5h1');
const database = icon('M4 5a8 3 0 1 0 16 0a8 3 0 1 0-16 0M4 5v14a8 3 0 0 0 16 0V5M4 12a8 3 0 0 0 16 0');
scene('stack', `${head('Docker Compose · PostgreSQL option','One gateway for your team.')}
  <div class="row deployment">
    <div class="service panel stack">${server}Rust gateway<span class="sub">Routing and budgets</span></div>
    ${line}
    <div class="service panel stack">${database}PostgreSQL 17<span class="sub">Isolated database container</span></div>
  </div>`);
rise('#stack .head',23.7);
rise('.deployment',23.98);
rise('.service',24.38,1);
traffic('.deployment',24.48,4.5);
leave('#stack',28.63);
boardAt(29.05,5.7);
leave('#pool',34.43);

// The full-width desktop leads into the per-login handoff.
scene('desktop', '<img src="github-demo/assets/desktop.png" width="1664" height="936" alt="Alice’s desktop sharing controls">');
rise('#desktop img',34.85);
motion('#desktop img',34.85,3.4,[{scale:'.965'},{scale:'1.065'}],{easing:'linear'});
leave('#desktop',37.83);
scene('direct', `${head('Gateway-direct · Opt in per login','Share while your laptop sleeps.')}
  <div class="row chain">
    <div class="panel stack">
      <div class="device stack"><div class="moon">${icon('M21 14A9 9 0 0 1 10 3a9.2 9.2 0 1 0 11 11Z')}</div><div class="lid stack">${mark}</div><div class="base"></div></div>
      Alice’s laptop<span class="sub">Refresh token stays here</span>
    </div>
    ${line}
    <div class="panel stack vault">${lock}RAM-only vault<span class="sub">Short-lived access token</span><span class="badge">Gateway still sharing</span></div>
    ${line}
    <div class="panel stack owner"><em class="mono">/owner</em>Remote controls<span class="sub">Pause or adjust shares</span><div class="wipe">Stop &amp; wipe token</div></div>
  </div>
  <div class="footnote sub">Sharing ends when the token expires or the offline window closes.</div>`);
rise('#direct .head',38.25);
rise('.chain .panel',38.35,.31);
rise('.chain svg.links',38.64,.29);
motion('.lid',38.97,1.05,[{transform:'rotateX(0)'},{transform:'rotateX(-88deg)'}]);
traffic('.chain',38.66,5.84);
rise('.moon',39.74);
rise('.vault .badge',39.9);
rise('#direct .footnote',40.3);
rise('.wipe',41.63);
motion('.wipe',43.27,.56,[{transform:'scale(1)'},{transform:'scale(.95)',background:'#702936'},{transform:'scale(1)'}]);
leave('#direct',44.28);

scene('apps', `${head('Relay account','Keep your own login.')}
  <div class="row tools">
    <div class="terminal panel"><div class="kicker">Terminal</div>
      ${['claude','codex','agy'].map(name => `<div class="cmd"><em>$</em><code>relay ${name}</code></div>`).join('')}
    </div>
    <div class="connect panel"><div class="kicker">Other apps</div>
      <div class="chips">${['T3 Code','Zed','VS Code','Cursor','Conductor','herdr'].map(name => `<div class="chip">${name}</div>`).join('')}</div>
    </div>
  </div>
  <div class="footnote sub">Use a separate provider, a repository setting or the editor’s terminal.</div>`);
rise('#apps .head',44.7);
rise('.terminal',44.83);
rise('.cmd',45.12,1.07,.36);
motion('.cmd code',45.16,.77,[{clipPath:'inset(0 100% 0 0)'},{clipPath:'inset(0 0 0 0)'}],{easing:'steps(11)'},1.07);
motion('.terminal',44.7,3.92,[{translate:'420px 0',offset:0},{translate:'420px 0',offset:.77},{translate:'0 0'}],{easing:'linear'});
rise('.connect',48.53);
rise('.chip',48.72,.66);
rise('#apps .footnote',51.9);
leave('#apps',55.68);

const rules = [
  ['Provider Isolation','M3 6h15m-4-4 4 4-4 4M21 18H6m4-4-4 4 4 4'],
  ['Allowlist Re-encoding','M4 3h12v5M4 3v18h12v-3M8 9h3M8 14h2m3-1 3 3 6-7'],
  ['Zero Secrets in Logs','M2 12Q12-2 22 12Q12 26 2 12ZM3 3l18 18M9 12a3 3 0 1 0 6 0 3 3 0 1 0-6 0'],
  ['MIT Open Source','M8 6l-6 6 6 6M16 6l6 6-6 6M14 3l-4 18']
];
scene('security', `${head('Security & source','What the relay enforces.')}
  <div class="rules">${rules.map(([title,path]) => `<div class="rule panel row">${icon(path)}${title}</div>`).join('')}</div>`);
rise('#security .head',56.1);
rise('.rule',56.24,.48);
leave('#security',60.83);

scene('download', `<div class="kicker">Download</div>${brand}
  <div class="address">agent-relay.debopamchowdhury.com</div>
  <div class="row">macOS<i></i>Windows<i></i>Linux</div>`);
rise('#download > *',61.25,.17);
motion('#download .mark',61.43,1.14,[{transform:'rotate(-130deg)'},{transform:'none'}]);
motion('#download .brand',62.65,4.66,[{scale:'1'},{scale:'1.045'}],{easing:'linear'});
