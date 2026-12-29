(() => {
  // tided-driver-browser puts this script in a page before the page's own scripts run. It counts
  // the one-shot timers the page has set and not yet run, so that the driver can tell a page
  // that is done from one that has put work off. A timer runs when and as it would without the
  // count, and the count is not hidden: it is the page's to read at window.tidedTimers.
  if (window.top !== window || window.tidedTimers) return;
  // A timer shorter than FLOOR or longer than CAP (milliseconds) is not counted. A timer set by
  // the callback of a counted one is counted DEPTH levels down, while the delays down the chain
  // add up to no more than CAP. Repeating timers are never counted.
  const FLOOR = __FLOOR__;
  const CAP = __CAP__;
  const DEPTH = __DEPTH__;
  const set = window.setTimeout;
  const clear = window.clearTimeout;
  const clearRepeating = window.clearInterval;
  // Taken here, before a page can replace it. What follows calls nothing else that a page can
  // have replaced since: no method of a function, an array or a set.
  const call = Reflect.apply;
  // The page's cookies before its first script ran, or none where it may not read them.
  let cookies = '';
  try {
    cookies = document.cookie;
  } catch (_) {}
  // pending: counted timers still to run. fired: counted timers that have run. open: whether a
  // timer set outside the callback of a counted one is still counted; the driver sets it to
  // false once the page has gone quiet. started: when this document began, which tells it from
  // the one before it and the one after.
  const started = String(performance.timeOrigin);
  const state = { pending: 0, fired: 0, open: true, cookies, started };
  // The ids of the counted timers that are still to run, and how many they are.
  const counted = Object.create(null);
  let pending = 0;
  // While the callback of a timer in a counted chain runs: how far down the chain it is, and the
  // delays down to it.
  let level = 0;
  let sum = 0;

  const forget = (id) => {
    if (!counted[id]) return;
    delete counted[id];
    pending -= 1;
    state.pending = pending;
  };

  window.setTimeout = function setTimeout(handler, delay, ...rest) {
    const ms = typeof delay === 'number' || typeof delay === 'string' ? +delay : NaN;
    const first = level === 0;
    if (typeof handler !== 'function' || (first && !(state.open && ms >= FLOOR && ms <= CAP))) {
      return call(set, this, arguments);
    }
    const mine = level + 1;
    const total = sum + (ms > 0 ? ms : 0);
    const counts = mine <= DEPTH && ms >= FLOOR && total <= CAP;
    let id = 0;
    const run = function () {
      forget(id);
      const outerLevel = level;
      const outerSum = sum;
      level = mine;
      sum = total;
      try {
        return call(handler, this, rest);
      } finally {
        level = outerLevel;
        sum = outerSum;
        if (counts) state.fired += 1;
      }
    };
    id = call(set, this, [run, delay]);
    if (counts) {
      counted[id] = true;
      pending += 1;
      state.pending = pending;
    }
    return id;
  };

  // Either function stops a timer of either kind, so both keep the count right. The engine reads
  // an id as a 32-bit integer, whatever it is given as: so does this, once.
  window.clearTimeout = function clearTimeout(id) {
    const timer = id | 0;
    forget(timer);
    return call(clear, this, [timer]);
  };
  window.clearInterval = function clearInterval(id) {
    const timer = id | 0;
    forget(timer);
    return call(clearRepeating, this, [timer]);
  };

  window.tidedTimers = state;
})();
