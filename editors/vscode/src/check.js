// Everything that does not need VS Code: finding the executable and reading its reports.
"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

/** Finds rslpython in PATH and then where the installers put it. */
function findExecutable(env = process.env, platform = process.platform, home = os.homedir()) {
  const windows = platform === "win32";
  const name = windows ? "rslpython.exe" : "rslpython";
  const directories = (env.PATH ?? env.Path ?? "").split(path.delimiter).filter(path.isAbsolute);
  if (windows && env.LOCALAPPDATA) {
    directories.push(path.join(env.LOCALAPPDATA, "Programs", "rslpython"));
  }
  directories.push(path.join(home, ".local", "bin"), path.join(home, ".cargo", "bin"));
  return directories.map((directory) => path.join(directory, name)).find(isExecutable);
}

function isExecutable(file) {
  try {
    fs.accessSync(file, fs.constants.X_OK);
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
}

const TITLE = /^\[(E\d{4})\] (Error|Warning): (.*)$/;
const PLACE = /^\s*╭─\[ (.*):(\d+):(\d+) \]$/;
const NOTE = /^\s*│ (?:Note|Help)(?: \d+)?: (.*)$/;

/**
 * Reads the report that `rslpython --check` prints.
 * Lines and columns count from 1, columns and lengths are in characters.
 */
function parseReport(text) {
  const found = [];
  let current;
  for (const line of text.split(/\r?\n/)) {
    const title = TITLE.exec(line);
    if (title) {
      current = { code: title[1], severity: title[2].toLowerCase(), message: title[3], length: 0 };
      continue;
    }
    if (!current) continue;
    const place = PLACE.exec(line);
    if (place) {
      Object.assign(current, { file: place[1], line: Number(place[2]), column: Number(place[3]) });
      found.push(current);
      continue;
    }
    const note = NOTE.exec(line);
    if (note) {
      current.message += `\n${note[1]}`;
    } else if (current.line && !current.length) {
      // The first underline after the place shows how long the wrong part is.
      const underline = /^\s*│ +([─┬]+)\s*$/.exec(line);
      if (underline) current.length = underline[1].length;
    } else if (!current.line && line.trim()) {
      current.message += `\n${line}`;
    }
  }
  return found;
}

/** Converts a place in characters to a range in the UTF-16 units that VS Code counts. */
function rangeInLine(text, column, length) {
  const characters = Array.from(text);
  const start = characters.slice(0, column - 1).join("").length;
  const rest = characters.slice(column - 1);
  const word = /^[\p{L}\p{N}_]+/u.exec(rest.join(""));
  const size = length ? rest.slice(0, length).join("").length : (word?.[0].length ?? 1);
  return [start, start + Math.max(size, 1)];
}

module.exports = { findExecutable, parseReport, rangeInLine };
