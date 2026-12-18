import { drawOrbit } from './orbit.js';
import { platforms, currentPlatform, resolveFile } from './downloads.js';

const $ = selector => document.querySelector(selector);
const menu = $('#menu');
const nav = $('#navigation');
function showMenu(open) {
  nav.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', String(open));
}
menu.onclick = () => showMenu(!nav.classList.contains('open'));
document.addEventListener('click', e => { if (!menu.contains(e.target)) showMenu(false); });
document.addEventListener('keydown', e => {
  if (e.key === 'Escape' && nav.classList.contains('open')) {
    showMenu(false);
    menu.focus();
  }
});

const video = $('video');
const shot = $('#shot');
const tour = $('.tour');
const tabs = [...document.querySelectorAll('[data-view]')];
const views = {
  desktop: [$('.tour h2').textContent, $('.tour p').textContent, ['relay claude', 'relay codex', 'relay agy']],
  circles: ['Pair with a friend.', 'Compare all four words over a trusted channel, then choose what each of you can share.', ['Copy a new invite', 'Can use my quota', 'Can receive my prompts']],
  dashboard: ['Manage the team pool.', 'Invite a computer, set its share or spending limits, and watch the pool from the gateway.', ['Add person', 'Show the pool in the apps', 'Pause relay']],
  owner: ['Control a login remotely.', 'Keep your Gateway-direct owner link private. Use it from your phone to adjust shares, pause, or wipe a token.', ['Copy remote owner link', 'Pause', 'Stop & wipe token']],
};
let selected, interacted = false;
function select(view) {
  selected = view;
  for (const tab of tabs) tab.setAttribute('aria-pressed', String(tab.dataset.view === view));
  video.hidden = view !== 'demo';
  shot.hidden = true;
  tour.hidden = !video.hidden;
  if (!video.hidden) return;
  video.pause();
  const [title, description, steps] = views[view];
  $('.tour h2').textContent = title;
  $('.tour p').textContent = description;
  $('.examples').replaceChildren(...steps.map(step => element('code', step)));
  const image = new Image();
  image.onload = () => {
    if (selected !== view) return;
    shot.alt = 'Agent Relay — ' + $(`[data-view="${view}"]`).textContent;
    shot.src = image.src;
    shot.hidden = false;
    tour.hidden = true;
  };
  image.src = `/shots/${view}.png`;
}
for (const tab of tabs) tab.onclick = () => {
  interacted = true;
  select(tab.dataset.view);
};
function ready() {
  tabs[0].hidden = false;
  if (!interacted) select('demo');
}
function unavailable() {
  tabs[0].hidden = true;
  if (selected === 'demo') select('desktop');
}
video.addEventListener('loadedmetadata', ready);
video.addEventListener('error', unavailable);
$('video source').addEventListener('error', unavailable);
select('desktop');
if (video.readyState >= 1) ready();

function element(tag, text) {
  const node = document.createElement(tag);
  node.textContent = text;
  return node;
}
function icon(id) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS(svg.namespaceURI, 'use');
  use.setAttribute('href', '#' + id);
  svg.append(use);
  return svg;
}

function copyAction(button, value, fallback) {
  const label = button.querySelector('span') || button;
  const original = label.textContent;
  let timer;
  button.onclick = async () => {
    try {
      await navigator.clipboard.writeText(value);
      label.textContent = 'Copied!';
    } catch {
      fallback();
      label.textContent = 'Select and copy';
    }
    clearTimeout(timer);
    timer = setTimeout(() => { label.textContent = original; }, 2000);
  };
}
async function setup() {
  const response = await fetch('/setup.txt');
  if (!response.ok) throw new Error('Setup prompt unavailable');
  const prompt = await response.text();
  $('#instructions').textContent = prompt;
  const copy = $('#copy-prompt');
  copy.disabled = false;
  copyAction(copy, prompt, () => {
    $('details').open = true;
    window.getSelection().selectAllChildren($('#instructions'));
  });
}
setup().catch(() => {
  $('#copy-prompt').hidden = true;
  $('details').hidden = true;
});

function fileRow(file) {
  const row = element('div', '');
  row.className = 'file';
  if (!file.href) {
    row.append(element('span', file.label + ' · Not published'));
    return row;
  }
  const link = element('a', file.label);
  link.href = file.href;
  link.prepend(icon('down'));
  row.append(link);
  if (file.sha256) {
    const size = element('span', (file.size / 1048576).toFixed(1) + ' MiB');
    size.title = file.size.toLocaleString() + ' bytes';
    const hash = element('button', '');
    hash.title = file.sha256;
    hash.setAttribute('aria-label', 'Copy SHA-256 for ' + file.href.split('/').pop());
    hash.append(icon('copy'), element('span', 'SHA-256'));
    hash.lastChild.setAttribute('aria-live', 'polite');
    copyAction(hash, file.sha256, () => window.prompt('Copy SHA-256', file.sha256));
    row.append(size, hash);
  }
  return row;
}

async function downloads() {
  const section = $('#downloads');
  // A direct link can reach the end of the document before the cards exist.
  const initialAnchor = location.hash === '#downloads';
  const platform = await currentPlatform(navigator);
  let manifest;
  try {
    const response = await fetch('/downloads/manifest.json', { signal: AbortSignal.timeout(5000) });
    if (response.ok) {
      const data = await response.json();
      if (Array.isArray(data?.downloads)) manifest = data;
    }
  } catch { /* A publisher can also serve the stable filenames directly. */ }
  if (!manifest) $('#version').textContent = 'Release metadata is unavailable. These links use the default filenames.';
  else if (typeof manifest.version === 'string') $('#version').textContent = 'Version ' + manifest.version;
  for (const entry of platforms) {
    const card = element('article', '');
    const title = element('h3', entry.name);
    title.append(element('small', entry.cpu));
    const files = entry.files.map(file => resolveFile(entry, file, manifest));
    card.append(title, element('p', entry.note), ...files.map(fileRow));
    $('#platforms').append(card);
    if (entry === platform && files[0].href) {
      $('#download').href = files[0].href;
      $('#download span').textContent = 'Download for ' + entry.name + (entry.cpu === 'ARM64' ? ' ARM64' : '');
    }
  }
  if (initialAnchor && location.hash === '#downloads' && section.getBoundingClientRect().top > 100) {
    section.scrollIntoView();
  }
}
void downloads();
drawOrbit($('#orbit'));
