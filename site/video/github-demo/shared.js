// Both films use the Hyperframes Web Animations adapter. Times are absolute seconds.
const mark = `<svg class="mark" viewBox="0 0 24 24">
  <path d="M3.6 12.2A8.5 8.5 0 0 1 17.8 5.6"/><path d="M20.4 11.8A8.5 8.5 0 0 1 6.2 18.4"/>
</svg>`;
const brand = `<div class="brand">${mark}Agent Relay</div>`;
const icon = path => `<svg class="icon" viewBox="0 0 24 24"><path d="${path}"/></svg>`;
const lock = icon('M5 10h14v11H5z M8 10V7a4 4 0 0 1 8 0v3 M12 14v3');
const head = (label, title) => `<div class="head row spread"><div><div class="kicker">${label}</div>
  <h2>${title}</h2></div>${brand}</div>`;
const check = (label, on) => `<div class="option"><span class="box">${on ? '<span class="tick"></span>' : ''}</span>${label}</div>`;
function laptop(friend, share) {
  return `<div class="laptop">
    <div class="peer">${friend}<span class="badge">Ready · Direct</span></div>
    <div class="phrase"><div class="sub">Compare all four words</div><code>spider canyon spring raven</code></div>
    ${check('Can use my quota', share)}${check('Can receive my prompts', !share)}
  </div>`;
}
function arcs(paths, viewBox) {
  const lines = paths.map(d => `<path d="${d}" pathLength="200"/>`).join('');
  return `<svg class="links" viewBox="${viewBox}">${lines}<g class="flow">${lines}</g></svg>`;
}
document.querySelector('#circle').innerHTML = `
  ${head('Private circles', 'Pair with a friend.')}
  <div class="pair">${laptop('Bob', true)}
    <div class="bridge stack">${lock}${arcs(['M0 8H320'], '0 0 320 16')}<div class="mono">Encrypted QUIC</div></div>
    ${laptop('Alice', false)}
  </div>
  <div class="footnote row sub"><span>5-hour tokens <em>1,000,000</em></span><span>Weekly tokens <em>4,000,000</em></span><span>Slots <em>2</em></span></div>`;
function nodes(state, ...names) {
  return `<div class="nodes">${names.map(name => `<div class="cell"><i class="dot"></i>${name}<span class="sub">${state}</span></div>`).join('')}</div>`;
}
document.querySelector('#pool').innerHTML = `
  ${head('Team pool', 'Follow live traffic.')}
  <div class="board panel">
    <div class="row spread sub">Consumers<span class="badge">Live</span>Donors</div>
    <div class="map row spread">
      ${arcs(['M355 116C512 116 492 172 660 172','M355 228C512 228 492 172 660 172',
        'M880 172C1040 172 1020 116 1183 116','M880 172C1040 172 1020 228 1183 228'], '0 0 1540 344')}
      ${nodes('Active','Bob','Dana')}
      <div class="hub stack"><div class="matrix"></div>Gateway</div>
      ${nodes('Serving','Alice','Charlie')}
    </div>
    <div class="caps">
      <div class="cap"><div class="row spread">Bob’s budget<span class="mono">20M / hour · 100M / day</span></div><div class="meter"><i style="width:32%"></i></div></div>
      <div class="cap"><div class="row spread">Alice’s caps<span class="mono">5h · 40% · Weekly · 30%</span></div><div class="meter"><i style="width:40%"></i></div></div>
    </div>
  </div>`;

// Fill only backwards for entrances that have a later exit on the same property.
function motion(selector, start, duration, frames, options = {}, stagger = 0) {
  document.querySelectorAll(selector).forEach((el, i) => el.animate(frames, {
    delay:(start + i * stagger) * 1000, duration:duration * 1000,
    easing:'cubic-bezier(.2,.74,.18,1)', fill:'both', ...options
  }));
}
function rise(selector, at, stagger = 0, duration = .68) {
  motion(selector, at, duration, [{opacity:0,transform:'translateY(34px)'},{opacity:1,transform:'none'}],
    {fill:'backwards'}, stagger);
}
function leave(selector, at, duration = .42) {
  motion(selector, at, duration, [{opacity:1,transform:'none'},{opacity:0,transform:'translateY(-32px)'}],
    {fill:'forwards',easing:'cubic-bezier(.55,0,.8,.3)'});
}
function traffic(selector, at, duration) {
  motion(selector + ' .flow',at,duration,[{strokeDashoffset:'0'},{strokeDashoffset:String(-200 * Math.ceil(duration / 1.5))}],{easing:'linear'});
}
function pairAt(at, length) {
  rise('#circle .head', at);
  rise('.laptop', at + .06, .16);
  rise('.bridge', at + length * .15);
  traffic('.bridge',at,length);
  rise('.phrase', at + length * .32, .12);
  rise('.tick', at + length * .54, .2);
  rise('.peer .badge', at + length * .62, .13);
  rise('.footnote span', at + length * .68, .12);
}
function boardAt(at, length) {
  rise('#pool .head',at);
  rise('.board',at + .08);
  rise('.cell',at + .16,.1);
  traffic('.map',at,length);
  rise('.cap',at + length * .36,.18);
  motion('.cap i',at + length * .48,1,[{transform:'scaleX(0)'},{transform:'scaleX(1)'}],{},.2);
}
