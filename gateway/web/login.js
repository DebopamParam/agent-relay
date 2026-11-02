/* Codex Relay: admin token login. POST /api/login, then go to the dashboard. */
(() => {
  'use strict';
  const form = document.getElementById('login');
  const input = document.getElementById('token');
  const err = document.getElementById('err');
  const go = document.getElementById('go');
  input.focus();
  const fail = (msg) => { err.textContent = msg; err.hidden = false; input.focus(); input.select(); };
  input.addEventListener('input', () => { err.hidden = true; });
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const token = input.value.trim();
    if (!token) return fail('Enter the admin token.');
    go.disabled = true;
    go.innerHTML = '<span class="spinner"></span>Signing in';
    try {
      const res = await fetch('/api/login', {
        method: 'POST', credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
      });
      if (res.ok) { location.replace('/'); return; }
      fail(res.status === 401 ? 'That token didn’t match.' : `The gateway answered ${res.status}. Try again.`);
    } catch {
      fail('Can’t reach the gateway.');
    }
    go.disabled = false;
    go.textContent = 'Sign in';
  });
})();
