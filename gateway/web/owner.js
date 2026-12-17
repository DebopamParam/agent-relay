// The capability stays in this page's memory. No cookies or browser storage.
const key = location.hash.slice(1);
history.replaceState(null, '', location.pathname);
const el = id => document.getElementById(id);
let revision;
async function change(action) {
  const owner = {paused: el('paused').checked, five_hour: +el('five').value, week: +el('week').value};
  try {
    const response = await fetch('/v2/hosted/owner', {
      method: 'POST', credentials: 'omit', redirect: 'error',
      headers: {'Content-Type': 'application/json', Authorization: 'Bearer ' + key},
      body: JSON.stringify({action, revision, owner}),
    });
    if (!response.ok && response.status !== 409) throw Error();
    const state = await response.json();
    revision = state.revision;
    el('controls').hidden = state.state === 'revoked';
    el('paused').checked = state.owner.paused;
    el('five').value = state.owner.five_hour;
    el('week').value = state.owner.week;
    el('state').textContent = (response.status === 409 ? 'Settings changed elsewhere. Review and retry. ' : '') +
      (state.state === 'revoked' ? 'Token removed' : state.state.replaceAll('_', ' ')) +
      (state.until ? ' · lease ends by ' + new Date(state.until * 1000).toLocaleString() : '');
  } catch {
    el('state').textContent = 'No confirmation. Reopen the private link or revoke access with the provider.';
  }
}
el('controls').onsubmit = event => { event.preventDefault(); change('update'); };
el('stop').onclick = () => change('revoke');
change('state');
