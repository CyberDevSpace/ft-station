// SPDX-License-Identifier: GPL-3.0-only
// The window "QSO log". The station's page, which opened it, fills it and speaks for it with the
// program: a connection of its own would count as an interface where the operator is asked
// questions, and this window shows none of them. Here is only the hold on that page: loaded
// again, it takes this window over; closed, the window says that it is behind.
'use strict';

let served = null;

function hold() {
  const page = window.opener;
  const serve = page && !page.closed ? page.serveLogbook : null;
  document.getElementById('gone').hidden = !!serve;
  if (serve && serve !== served) serve(window);
  served = serve;
}

hold();
setInterval(hold, 1000);
