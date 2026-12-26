//! JavaScript side of the sandbox: the `pm` object, `console` and `setTimeout`.
//!
//! The bootstrap below is evaluated once per run, before the user script. Its
//! central design choice is the **live mirror**: every variable layer is a
//! plain JavaScript object on `globalThis.__vars`, and each `pm.*` accessor
//! reads and writes that object directly. A write is therefore visible to the
//! very next read inside the same script — no round trip through Rust, no
//! snapshot to refresh.
//!
//! Rust reads the mirror back exactly once, after the script has finished.

/// Global name of the live variable mirror.
pub const VARS_GLOBAL: &str = "__vars";

/// Global name of the console line buffer.
pub const CONSOLE_GLOBAL: &str = "__console";

/// Global name of the `pm.test` record list, read once after the script ends.
pub const TESTS_GLOBAL: &str = "__tests";

/// Global name of the timer callback table.
pub const TIMERS_GLOBAL: &str = "__timers";

/// Id reserved for the host's own "queue is empty, wake the promise" timer.
///
/// JavaScript's `setTimeout` hands out ids starting at `1`, so the top of the
/// `u64` range can never collide with a script-visible timer.
pub const DRIVER_TIMER_ID: u64 = u64::MAX;

/// Builds the small driver promise that gives [`super::runtime`] something to
/// hand to `Promise::finish`.
///
/// The host resolves it only once every timer and assertion has settled, so
/// `finish` reports `WouldBlock` — and the loop gets a chance to fire timers —
/// as long as any `setTimeout` callback is still waiting.
pub const DRIVER_JS: &str = r#"
(function () {
  "use strict";
  var resolveFn = null;
  var promise = new Promise(function (resolve) { resolveFn = resolve; });
  globalThis.__drive = {
    promise: promise,
    resolve: function () {
      if (typeof resolveFn === "function") {
        var fn = resolveFn;
        resolveFn = null;
        fn(0);
      }
    }
  };
  return promise;
})()
"#;

/// The sandbox prelude. Assumes `globalThis.__boot` and `globalThis.__host`
/// were installed by Rust before it runs.
pub const BOOTSTRAP_JS: &str = r#"
(function () {
  "use strict";

  var boot = globalThis.__boot;
  if (!boot) {
    throw new Error("script sandbox is missing its bootstrap context");
  }

  // ---- live mirror -------------------------------------------------------
  var vars = {
    local: boot.vars.local || {},
    data: boot.vars.data || {},
    environment: boot.vars.environment || {},
    collection: boot.vars.collection || {},
    globals: boot.vars.globals || {}
  };
  globalThis.__vars = vars;

  var precedence = ["local", "data", "environment", "collection", "globals"];

  function own(store, key) {
    return Object.prototype.hasOwnProperty.call(store, key);
  }

  function read(store, key) {
    var name = String(key);
    return own(store, name) ? store[name] : undefined;
  }

  function write(store, key, value) {
    var name = String(key);
    if (value === undefined || value === null) {
      store[name] = "";
    } else {
      store[name] = String(value);
    }
  }

  function has(store, key) {
    return own(store, String(key));
  }

  function unset(store, key) {
    delete store[String(key)];
  }

  function clear(store) {
    var keys = Object.keys(store);
    for (var i = 0; i < keys.length; i += 1) {
      delete store[keys[i]];
    }
  }

  function snapshot(store) {
    var out = {};
    var keys = Object.keys(store);
    for (var i = 0; i < keys.length; i += 1) {
      out[keys[i]] = store[keys[i]];
    }
    return out;
  }

  // Merged read across all five layers, highest precedence first.
  function lookup(key) {
    var name = String(key);
    for (var i = 0; i < precedence.length; i += 1) {
      var store = vars[precedence[i]];
      if (store && own(store, name)) {
        return store[name];
      }
    }
    return undefined;
  }

  // ---- console -----------------------------------------------------------
  var lines = [];
  globalThis.__console = lines;

  function stringify(value) {
    if (typeof value === "string") {
      return value;
    }
    if (value instanceof Error) {
      return value.name + ": " + value.message;
    }
    try {
      var text = JSON.stringify(value);
      if (typeof text === "string") {
        return text;
      }
    } catch (ignored) {
      // circular structures and friends fall through
    }
    try {
      return String(value);
    } catch (ignored) {
      return "[unprintable]";
    }
  }

  function record(args) {
    var parts = [];
    for (var i = 0; i < args.length; i += 1) {
      parts.push(stringify(args[i]));
    }
    lines.push(parts.join(" "));
  }

  var consoleObj = globalThis.console || {};
  consoleObj.log = function () { record(arguments); };
  consoleObj.warn = function () { record(arguments); };
  consoleObj.error = function () { record(arguments); };
  consoleObj.info = function () { record(arguments); };
  consoleObj.debug = function () { record(arguments); };
  globalThis.console = consoleObj;

  // ---- layers ------------------------------------------------------------
  function accessor(name) {
    return {
      get: function (key) { return read(vars[name], key); },
      set: function (key, value) { write(vars[name], key, value); },
      has: function (key) { return has(vars[name], key); },
      unset: function (key) { unset(vars[name], key); },
      clear: function () { clear(vars[name]); },
      toObject: function () { return snapshot(vars[name]); },
      all: function () { return snapshot(vars[name]); }
    };
  }

  // ---- {{ }} interpolation, against the live mirror ----------------------
  // Mirrors the Rust interpolation rules: unresolved placeholders survive
  // verbatim, `{{}}` is left alone, and `$`-prefixed dynamic names belong to
  // the Rust side, so they are also kept as written here.
  function replaceIn(input) {
    if (input === undefined || input === null) {
      return "";
    }
    var text = String(input);
    var out = "";
    var rest = text;

    for (;;) {
      var start = rest.indexOf("{{");
      if (start < 0) {
        out += rest;
        break;
      }
      out += rest.slice(0, start);

      var afterOpen = rest.slice(start + 2);
      var end = afterOpen.indexOf("}}");
      if (end < 0) {
        out += rest.slice(start);
        break;
      }

      var name = afterOpen.slice(0, end).trim();
      var literal = rest.slice(start, start + 2 + end + 2);

      if (name === "") {
        out += literal;
      } else if (name.charAt(0) === "$") {
        out += literal;
      } else {
        var found = lookup(name);
        out += (found === undefined) ? literal : found;
      }

      rest = afterOpen.slice(end + 2);
    }

    return out;
  }

  var variables = accessor("local");
  variables.get = function (key) { return lookup(key); };
  variables.set = function (key, value) { write(vars.local, key, value); };
  variables.has = function (key) { return lookup(key) !== undefined; };
  variables.unset = function (key) { unset(vars.local, key); };
  variables.clear = function () { clear(vars.local); };
  variables.replaceIn = replaceIn;
  variables.toObject = function () {
    var out = {};
    for (var i = precedence.length - 1; i >= 0; i -= 1) {
      var store = vars[precedence[i]] || {};
      var keys = Object.keys(store);
      for (var j = 0; j < keys.length; j += 1) {
        out[keys[j]] = store[keys[j]];
      }
    }
    return out;
  };

  // ---- pm ----------------------------------------------------------------
  var pm = globalThis.pm || {};
  pm.variables = variables;
  pm.environment = accessor("environment");
  pm.globals = accessor("globals");
  pm.collectionVariables = accessor("collection");
  pm.info = { eventName: boot.eventName };

  // ---- pm.request / pm.response (Task 8) ---------------------------------
  // Read-only snapshots of what the host handed over. Scripts may read every
  // field but mutating them changes nothing the host sees, which matches
  // Postman's semantics: request edits go through pm.* setters, not mutation.
  pm.request = boot.request || {};
  pm.request.get = function (name) {
    var headers = (boot.request && boot.request.headers) || [];
    name = String(name).toLowerCase();
    for (var i = 0; i < headers.length; i += 1) {
      if (String(headers[i].key).toLowerCase() === name) {
        return headers[i].value;
      }
    }
    return undefined;
  };
  pm.response = boot.response
    ? {
        code: boot.response.status,
        status: boot.response.statusText,
        headers: boot.response.headers || [],
        body: boot.response.bodyText,
        responseTime: boot.response.elapsedMs,
        size: boot.response.sizeBytes,
        truncated: !!boot.response.truncated,
        text: function () { return this.body; },
        json: function () { return JSON.parse(this.body); },
        get: function (name) {
          name = String(name).toLowerCase();
          for (var i = 0; i < this.headers.length; i += 1) {
            if (String(this.headers[i].key).toLowerCase() === name) {
              return this.headers[i].value;
            }
          }
          return undefined;
        }
      }
    : undefined;

  // ---- pm.expect: a Chai-style `expect` subset (Task 9) ------------------
  // Chainable getters build the "actual expression"; terminal methods run the
  // comparison and throw on failure. `throw` is the contract: the runner turns
  // a throw inside pm.test into a failed TestResult.
  function Expect(actual, negated) {
    this.actual = actual;
    this.negated = !!negated;
  }
  // Language chain: pure sugar, changes nothing. These MUST be accessor
  // properties (getter, no own value): `expect(x).to.be.at.least(1)` reads
  // `to`/`be`/`at` as *properties* — a data property holding a function would
  // make `e.to.be` look up `be` on the function object (undefined), not return
  // the expectation. `a`/`an` stay real methods: they always take the type.
  // Each getter carries a no-op setter because strict-mode code in user
  // scripts may assign through the chain, and a getter-only property throws
  // "no setter" on assignment.
  var chain = ["to", "be", "been", "is", "that", "which", "and", "has", "have",
    "with", "at", "of", "same", "but", "does"];
  function chainGetter() { return this; }
  function chainSetter() {}
  for (var chainIndex = 0; chainIndex < chain.length; chainIndex += 1) {
    Object.defineProperty(Expect.prototype, chain[chainIndex], {
      get: chainGetter, set: chainSetter, configurable: true, enumerable: false
    });
  }
  Object.defineProperty(Expect.prototype, "not", {
    get: function () { return new Expect(this.actual, !this.negated); },
    set: function () {},
    configurable: true, enumerable: false
  });

  function assert(condition, message) {
    if (!condition) {
      throw new Error(message || "expectation failed");
    }
  }
  function AssertError(actual, expected, message) {
    return message + "（实际 " + safeShow(actual) + "，期望 " + safeShow(expected) + "）";
  }
  function safeShow(value) {
    if (value === undefined) { return "undefined"; }
    if (value === null) { return "null"; }
    if (typeof value === "string") { return JSON.stringify(value); }
    try { return JSON.stringify(value); } catch (e) { return String(value); }
  }
  function deepEqual(a, b) {
    if (a === b) { return true; }
    if (typeof a !== typeof b) { return false; }
    if (a === null || b === null || typeof a !== "object") { return a === b; }
    if (Array.isArray(a) !== Array.isArray(b)) { return false; }
    var ka = Object.keys(a), kb = Object.keys(b);
    if (ka.length !== kb.length) { return false; }
    for (var i = 0; i < ka.length; i += 1) {
      if (!own(b, ka[i]) || !deepEqual(a[ka[i]], b[ka[i]])) { return false; }
    }
    return true;
  }

  Expect.prototype.eql = function (expected) {
    var ok = deepEqual(this.actual, expected);
    if (this.negated) {
      assert(!ok, AssertError(this.actual, expected, "不期望该值"));
    } else {
      assert(ok, AssertError(this.actual, expected, "值不相等"));
    }
    return this;
  };
  Expect.prototype.equal = function (expected) {
    var ok = this.actual === expected;
    if (this.negated) {
      assert(!ok, AssertError(this.actual, expected, "不期望严格相等"));
    } else {
      assert(ok, AssertError(this.actual, expected, "严格相等失败"));
    }
    return this;
  };
  // `be` is dual-mode: with an argument it asserts strict equality (Chai's
  // `expect(x).to.be(true)`), without one it continues the chain so
  // `to.be.ok`, `to.be.at.least(1)` and friends work.
  // `a`/`an` assert the type: `expect("x").to.be.a("string")`. They are real
  // methods, not chain words — Chai reserves them for the type check.
  Expect.prototype.a = function (type) {
    if (arguments.length === 0) { return this; }
    var kind = this.actual === null ? "null"
      : Array.isArray(this.actual) ? "array"
      : typeof this.actual;
    var ok = kind === type;
    assert(this.negated ? !ok : ok,
      AssertError(kind, type, this.negated ? "类型意外匹配" : "类型不匹配"));
    return this;
  };
  Expect.prototype.an = Expect.prototype.a;
  Expect.prototype.instanceofFn = function (ctor) {
    var ok = this.actual instanceof ctor;
    assert(this.negated ? !ok : ok, "instanceof 断言失败");
    return this;
  };
  Expect.prototype.ok = function () {
    var ok = !!this.actual;
    assert(this.negated ? !ok : ok,
      AssertError(this.actual, "truthy", this.negated ? "不期望为真" : "期望为真"));
    return this;
  };
  Expect.prototype.true = function () {
    assert(this.negated ? this.actual === true : this.actual === true ? true : this.actual !== true,
      AssertError(this.actual, true, "期望 true"));
    if (!this.negated) { assert(this.actual === true, AssertError(this.actual, true, "期望 true")); }
    return this;
  };
  Expect.prototype.false = function () {
    if (!this.negated) { assert(this.actual === false, AssertError(this.actual, false, "期望 false")); }
    return this;
  };
  Expect.prototype.null = function () {
    if (!this.negated) { assert(this.actual === null, AssertError(this.actual, null, "期望 null")); }
    return this;
  };
  Expect.prototype.undefined = function () {
    if (!this.negated) { assert(this.actual === undefined, AssertError(this.actual, undefined, "期望 undefined")); }
    return this;
  };
  Expect.prototype.exist = function () {
    var ok = this.actual !== null && this.actual !== undefined;
    assert(this.negated ? !ok : ok, AssertError(this.actual, "存在", this.negated ? "不期望存在" : "期望存在"));
    return this;
  };
  Expect.prototype.empty = function () {
    var value = this.actual;
    var ok = value === null || value === undefined || value === "" ||
      (typeof value === "object" && Object.keys(value).length === 0);
    assert(this.negated ? !ok : ok, AssertError(this.actual, "empty", "期望为空"));
    return this;
  };
  Expect.prototype.above = function (n) {
    var ok = typeof this.actual === "number" && this.actual > n;
    assert(this.negated ? !ok : ok, AssertError(this.actual, "> " + n, "数值比较失败"));
    return this;
  };
  Expect.prototype.least = function (n) { return this.gte(n); };
  Expect.prototype.gte = function (n) {
    var ok = typeof this.actual === "number" && this.actual >= n;
    assert(this.negated ? !ok : ok, AssertError(this.actual, ">= " + n, "数值比较失败"));
    return this;
  };
  Expect.prototype.below = function (n) {
    var ok = typeof this.actual === "number" && this.actual < n;
    assert(this.negated ? !ok : ok, AssertError(this.actual, "< " + n, "数值比较失败"));
    return this;
  };
  Expect.prototype.most = function (n) { return this.lte(n); };
  Expect.prototype.lte = function (n) {
    var ok = typeof this.actual === "number" && this.actual <= n;
    assert(this.negated ? !ok : ok, AssertError(this.actual, "<= " + n, "数值比较失败"));
    return this;
  };
  Expect.prototype.within = function (lo, hi) {
    var ok = typeof this.actual === "number" && this.actual >= lo && this.actual <= hi;
    assert(this.negated ? !ok : ok, AssertError(this.actual, lo + ".." + hi, "范围断言失败"));
    return this;
  };
  Expect.prototype.match = function (pattern) {
    var re = typeof pattern === "string" ? new RegExp(pattern) : pattern;
    var ok = re !== null && re !== undefined && re.test(String(this.actual));
    assert(this.negated ? !ok : ok, AssertError(this.actual, String(pattern), "正则断言失败"));
    return this;
  };
  Expect.prototype.string = function (expected) {
    var ok = String(this.actual).indexOf(expected) !== -1;
    assert(this.negated ? !ok : ok, AssertError(this.actual, expected, "包含子串失败"));
    return this;
  };
  Expect.prototype.contain = function (needle) {
    var ok;
    if (typeof this.actual === "string") {
      ok = this.actual.indexOf(needle) !== -1;
    } else if (Array.isArray(this.actual)) {
      ok = this.actual.some(function (item) { return deepEqual(item, needle); });
    } else if (this.actual !== null && this.actual !== undefined) {
      ok = own(this.actual, needle);
    } else {
      ok = false;
    }
    assert(this.negated ? !ok : ok, AssertError(this.actual, needle, "包含断言失败"));
    return this;
  };
  Expect.prototype.include = Expect.prototype.contain;
  Expect.prototype.property = function (name, value) {
    var present = this.actual !== null && this.actual !== undefined && own(this.actual, name);
    var ok = present && (arguments.length < 2 || deepEqual(this.actual[name], value));
    assert(this.negated ? !ok : ok, AssertError(present ? this.actual[name] : undefined, value === undefined ? name : value, "属性断言失败"));
    return this;
  };
  Expect.prototype.nested = function (path, value) {
    var parts = String(path).split(".");
    var cursor = this.actual;
    for (var i = 0; i < parts.length; i += 1) {
      if (cursor === null || cursor === undefined || !own(cursor, parts[i])) { cursor = undefined; break; }
      cursor = cursor[parts[i]];
    }
    var ok = cursor !== undefined && (arguments.length < 2 || deepEqual(cursor, value));
    assert(this.negated ? !ok : ok, AssertError(cursor, value === undefined ? path : value, "嵌套属性断言失败"));
    return this;
  };
  Expect.prototype.lengthOf = function (n) {
    var len = this.actual === null || this.actual === undefined ? undefined : this.actual.length;
    var ok = len === n;
    assert(this.negated ? !ok : ok, AssertError(len, n, "长度断言失败"));
    return this;
  };
  Expect.prototype.membersOf = function (list) {
    var ok = Array.isArray(this.actual) && Array.isArray(list) &&
      this.actual.length === list.length &&
      list.every(function (item) {
        return this.some(function (other) { return deepEqual(other, item); });
      }, this.actual);
    assert(this.negated ? !ok : ok, AssertError(this.actual, list, "成员断言失败"));
    return this;
  };
  Expect.prototype.oneOf = function (list) {
    var ok = Array.isArray(list) && list.some(function (item) { return deepEqual(item, this.actual); }, this);
    assert(this.negated ? !ok : ok, AssertError(this.actual, list, "oneOf 断言失败"));
    return this;
  };
  Expect.prototype.keys = function () {
    var wanted = Array.prototype.slice.call(arguments);
    if (wanted.length === 1 && Array.isArray(wanted[0])) { wanted = wanted[0]; }
    var keys = Object.keys(this.actual || {});
    var ok = wanted.every(function (key) { return keys.indexOf(key) !== -1; });
    assert(this.negated ? !ok : ok, AssertError(keys, wanted, "键断言失败"));
    return this;
  };

  pm.expect = function (actual) { return new Expect(actual, false); };

  // ---- pm.test: collect named assertions instead of failing the script ---
  // Preserve registration order, including when promises settle out of order.
  // The host must not resolve its driver while a test is still pending.
  var testResults = [];
  var pendingTests = 0;
  globalThis.__drive.testsPending = function () { return pendingTests > 0; };
  function failTest(record, failure) {
    record.error = failure && failure.message ? String(failure.message) : String(failure);
  }
  async function awaitTest(record, result) {
    pendingTests += 1;
    try {
      await result;
      record.passed = true;
    } catch (failure) {
      failTest(record, failure);
    } finally {
      pendingTests -= 1;
    }
  }
  pm.test = function (name, fn) {
    var record = { name: String(name), passed: false, error: null };
    testResults.push(record);
    try {
      var result = fn();
      if (result && typeof result.then === "function") {
        awaitTest(record, result);
      } else {
        record.passed = true;
      }
    } catch (failure) {
      failTest(record, failure);
    }
    return undefined;
  };
  pm.test.skip = function (name) {
    // A skipped test is neither pass nor fail; the host sees no entry.
    void name;
  };
  globalThis.__tests = testResults;

  globalThis.pm = pm;

  // ---- timers ------------------------------------------------------------
  var timerSeq = 0;
  var timerFns = {};

  globalThis.__timers = {
    run: function (id) {
      var fn = timerFns[id];
      delete timerFns[id];
      if (typeof fn === "function") {
        return fn();
      }
      return undefined;
    },
    pending: function () { return Object.keys(timerFns).length; }
  };

  globalThis.setTimeout = function (fn, delay) {
    timerSeq += 1;
    var id = timerSeq;
    timerFns[id] = fn;
    var ms = Number(delay);
    if (!isFinite(ms) || ms < 0) {
      ms = 0;
    }
    globalThis.__host.setTimeout(id, ms);
    return id;
  };

  globalThis.clearTimeout = function (id) {
    delete timerFns[id];
    globalThis.__host.clearTimeout(id);
  };
})()
"#;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{BOOTSTRAP_JS, DRIVER_JS};
    use crate::model::ScriptPhase;
    use crate::script::{
        CancellationToken, DEFAULT_MEMORY_LIMIT, DEFAULT_STACK_LIMIT, ScopeSnapshot, ScriptEngine,
        ScriptError, ScriptInput,
    };

    fn post_response() -> ScriptInput {
        ScriptInput::new(ScriptPhase::PostResponse, ScopeSnapshot::new())
    }

    #[tokio::test]
    async fn async_tests_wait_for_timers_and_keep_rejections_as_failures_in_order() {
        let output = ScriptEngine::new()
            .execute(
                r#"
                pm.test("delayed", async () => {
                    const code = await new Promise(resolve => setTimeout(() => resolve(200), 5));
                    pm.expect(code).to.equal(999);
                });
                pm.test("success", async () => {
                    pm.expect(await Promise.resolve(200)).to.equal(200);
                });
                pm.test("rejected", () => Promise.reject(new Error("late failure")));
                pm.test("synchronous", () => pm.expect(true).to.equal(true));
                "#,
                post_response(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(output.tests.len(), 4);
        assert_eq!(output.tests[0].name, "delayed");
        assert!(!output.tests[0].passed);
        assert!(output.tests[0].error.is_some());
        assert!(output.tests[1].passed);
        assert!(!output.tests[2].passed);
        assert_eq!(output.tests[2].error.as_deref(), Some("late failure"));
        assert!(output.tests[3].passed);
    }

    #[tokio::test]
    async fn never_settling_test_times_out_instead_of_passing() {
        let result = ScriptEngine::with_limits(
            DEFAULT_MEMORY_LIMIT,
            DEFAULT_STACK_LIMIT,
            Duration::from_millis(30),
        )
        .execute(
            "pm.test('pending', async () => { await new Promise(() => {}); });",
            post_response(),
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(result, Err(ScriptError::Timeout)));
    }

    #[test]
    fn bootstrap_mentions_every_documented_entry_point() {
        for needle in [
            "globalThis.__vars",
            "pm.variables",
            "pm.environment",
            "pm.collectionVariables",
            "pm.globals",
            "pm.info",
            "replaceIn",
            "setTimeout",
            "clearTimeout",
        ] {
            assert!(
                BOOTSTRAP_JS.contains(needle),
                "bootstrap is missing {needle}"
            );
        }
    }

    #[test]
    fn driver_resolves_through_a_plain_promise() {
        assert!(DRIVER_JS.contains("new Promise"));
        assert!(DRIVER_JS.contains("globalThis.__drive"));
    }
}
