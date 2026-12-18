// Static filaments and dust follow the split ring. Draw once at a fixed
// resolution so the illustration needs neither a render loop nor a WebGL GPU.
export function drawOrbit(canvas) {
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  let seed = 42;
  const rand = () => (seed = (1664525 * seed + 1013904223) >>> 0) / 4294967296;
  const tau = Math.PI * 2;
  ctx.scale(2, 2);
  ctx.translate(300, 270);

  const light = ctx.createRadialGradient(0, 0, 30, 0, 0, 268);
  light.addColorStop(0, '#9bb3ff03');
  light.addColorStop(.55, '#9bb3ff1f');
  light.addColorStop(1, '#9bb3ff00');
  ctx.fillStyle = light;
  ctx.fillRect(-300, -270, 600, 540);

  function dot(x, y, size, alpha) {
    ctx.fillStyle = `rgba(184,203,255,${alpha})`;
    ctx.beginPath();
    ctx.arc(x, y, size, 0, tau);
    ctx.fill();
  }
  for (let i = 0; i < 1600; i++) {
    const a = rand() * tau, r = 260 * Math.sqrt(rand());
    dot(Math.cos(a) * r * 1.14, Math.sin(a) * r, rand() ** 4 + .25, rand() * .65 * (1 - (r / 260) ** 3));
  }
  const tracks = [[278, 113, -.42], [228, 215, -.3], [258, 170, .86]];
  for (const [rx, ry, tilt] of tracks) {
    ctx.save();
    ctx.rotate(tilt);
    ctx.strokeStyle = '#9bb3ff36';
    ctx.lineWidth = .75;
    ctx.beginPath();
    ctx.ellipse(0, 0, rx, ry, 0, 0, tau);
    ctx.stroke();
    for (let i = 0; i < 4; i++) {
      const a = rand() * tau, x = rx * Math.cos(a), y = ry * Math.sin(a);
      dot(x, y, 5, .12);
      dot(x, y, 1.9, .9);
    }
    ctx.restore();
  }

  ctx.globalCompositeOperation = 'lighter';
  // A slightly twisted ribbon of nested curves gives the open ends depth.
  for (let i = 0; i < 155; i++) {
    const phase = i / 155 * tau;
    const width = 7 + 28 * rand() ** 1.4;
    const start = -.26 + rand() * .26;
    const end = 5.16 + rand() * .24;
    ctx.lineWidth = .35 + rand() * .48;
    ctx.strokeStyle = `rgba(112,151,255,${.11 + rand() * .27})`;
    ctx.beginPath();
    for (let j = 0; j <= 260; j++) {
      const a = start + j / 260 * (end - start);
      const twist = phase + 2.5 * a;
      const r = 152 + width * Math.sin(twist) * (.8 + .35 * Math.sin(3 * a))
        + 9 * Math.sin(4 * a + phase * .6);
      const x = r * Math.cos(a) + 11 * Math.cos(twist);
      const y = r * Math.sin(a) + 14 * Math.cos(twist);
      ctx.lineTo(x, y);
    }
    ctx.stroke();
  }
  for (let i = 0; i < 11000; i++) {
    const a = rand() * 5.65 - .31;
    const r = 153 + (rand() - rand()) * 79 + 8 * Math.sin(4 * a);
    dot(r * Math.cos(a), r * Math.sin(a), .2 + rand() ** 3 * .85, rand() * .67);
  }
}
