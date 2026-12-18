// The first and last frames share the same desktop scale and position.
motion('.desktop',0,12,[
  {offset:0, opacity:1}, {offset:1.55/12, opacity:1}, {offset:1.85/12, opacity:0},
  {offset:9.6/12, opacity:0}, {offset:9.95/12, opacity:1}, {offset:1, opacity:1}
],{easing:'linear'});
motion('.desktop img',0,12,[
  {offset:0, transform:'scale(1)'}, {offset:1.12/12, transform:'scale(1)'},
  {offset:1.85/12, transform:'scale(1.035)'},
  {offset:9.6/12, transform:'scale(.96)'}, {offset:10.27/12, transform:'scale(1)'},
  {offset:1, transform:'scale(1)'}
],{easing:'linear'});
pairAt(1.85,3.6);
leave('#circle',5.45,.35);
boardAt(5.8,3.7);
leave('#pool',9.25,.35);
