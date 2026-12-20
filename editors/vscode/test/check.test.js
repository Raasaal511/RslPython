"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");
const { findExecutable, parseReport, rangeInLine } = require("../src/check");

const REPORT = `[E0202] Error: cannot assign \`str\` to annotated name \`n: int\`
   ╭─[ /my project/bad.rspy:3:5 ]
   │
 3 │ n = "text"
   │     ───┬──  
   │        ╰──── cannot assign \`str\` to annotated name \`n: int\`
   │ 
   │ Note: declared above
───╯
[E0102] Error: expected parameter name, found \`:\`
   ╭─[ C:\\work\\syn.rspy:1:7 ]
   │
 1 │ def f(:
   │       ┬  
   │       ╰── expected parameter name, found \`:\`
───╯
`;

test("reads every problem of a report", () => {
  assert.deepEqual(parseReport(REPORT), [
    {
      code: "E0202",
      severity: "error",
      message: "cannot assign `str` to annotated name `n: int`\ndeclared above",
      length: 6,
      file: "/my project/bad.rspy",
      line: 3,
      column: 5,
    },
    {
      code: "E0102",
      severity: "error",
      message: "expected parameter name, found `:`",
      length: 1,
      file: "C:\\work\\syn.rspy",
      line: 1,
      column: 7,
    },
  ]);
  assert.deepEqual(parseReport(REPORT.replaceAll("\n", "\r\n")), parseReport(REPORT));
  assert.deepEqual(parseReport(""), []);
});

test("converts characters to UTF-16 units", () => {
  assert.deepEqual(rangeInLine('n = "text"', 5, 6), [4, 10]);
  assert.deepEqual(rangeInLine('f("😀", имя)', 8, 3), [8, 11]);
  assert.deepEqual(rangeInLine("print(имя)", 7, 0), [6, 9]);
  assert.deepEqual(rangeInLine("x =", 4, 1), [3, 4]);
});

test("finds the executable in PATH, then in the install folders", () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "rslpython-"));
  const name = process.platform === "win32" ? "rslpython.exe" : "rslpython";
  const install = (...parts) => {
    const directory = path.join(home, ...parts);
    fs.mkdirSync(directory, { recursive: true });
    fs.writeFileSync(path.join(directory, name), "", { mode: 0o755 });
    return path.join(directory, name);
  };
  const find = (PATH) => findExecutable({ PATH }, process.platform, home);
  try {
    assert.equal(find(""), undefined);
    const local = install(".local", "bin");
    assert.equal(find(""), local);
    const first = install("tools");
    assert.equal(find(path.dirname(first)), first);
  } finally {
    fs.rmSync(home, { recursive: true });
  }
});
