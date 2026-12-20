"use strict";

const { execFile } = require("node:child_process");
const path = require("node:path");
const vscode = require("vscode");
const { findExecutable, parseReport, rangeInLine } = require("./check");

const LANGUAGE = "rslpython";
const INSTALL_URL = "https://github.com/Raasaal511/RslPython#install";

let problems;
let warnedAboutMissing = false;
/** The latest check of each file. An older one that ends later is ignored. */
const checks = new Map();

function activate(context) {
  problems = vscode.languages.createDiagnosticCollection(LANGUAGE);
  const command = (name, action) => vscode.commands.registerCommand(`rslpython.${name}`, action);
  const checkAutomatically = (document) => {
    const settings = vscode.workspace.getConfiguration(LANGUAGE, document.uri);
    if (settings.get("checkOnSave")) check(document, false);
  };
  const checkOpen = () => vscode.workspace.textDocuments.forEach(checkAutomatically);
  context.subscriptions.push(
    problems,
    command("run", () => withFile((file) => start("Run", [file.fsPath], file))),
    command("testFile", () => withFile((file) => start("Test", ["test", file.fsPath], file))),
    command("check", () => withFile((_, document) => check(document, true))),
    command("test", async () => {
      await vscode.workspace.saveAll(false);
      await start("Test", ["test"], vscode.window.activeTextEditor?.document.uri);
    }),
    command("repl", () => start("Interactive", [], vscode.window.activeTextEditor?.document.uri)),
    vscode.workspace.onDidOpenTextDocument(checkAutomatically),
    vscode.workspace.onDidSaveTextDocument(checkAutomatically),
    vscode.workspace.onDidCloseTextDocument((document) => {
      checks.delete(document.uri.toString());
      problems.delete(document.uri);
    }),
    vscode.workspace.onDidGrantWorkspaceTrust(checkOpen),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration(LANGUAGE)) checkOpen();
    }),
  );
  checkOpen();
}

/** Saves the file of the active editor and passes it on. */
async function withFile(action) {
  const document = vscode.window.activeTextEditor?.document;
  if (document?.languageId !== LANGUAGE) return;
  if (!(await document.save()) || document.uri.scheme !== "file") {
    vscode.window.showWarningMessage("RslPython: save the file first.");
    return;
  }
  await action(document.uri, document);
}

/** Imports are looked up from the folder of the project, so programs start there. */
function projectFolder(uri) {
  const folder = uri && vscode.workspace.getWorkspaceFolder(uri);
  if (folder) return folder.uri.fsPath;
  if (uri?.scheme === "file") return path.dirname(uri.fsPath);
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

function executable(uri) {
  const configured = vscode.workspace.getConfiguration(LANGUAGE, uri).get("executablePath");
  return configured || findExecutable();
}

async function reportMissing(asked) {
  if (warnedAboutMissing && !asked) return;
  warnedAboutMissing = true;
  const [install, settings] = ["How to Install", "Set Path"];
  const choice = await vscode.window.showErrorMessage(
    "RslPython: the rslpython executable was not found.",
    install,
    settings,
  );
  if (choice === install) {
    vscode.env.openExternal(vscode.Uri.parse(INSTALL_URL));
  } else if (choice === settings) {
    vscode.commands.executeCommand("workbench.action.openSettings", "rslpython.executablePath");
  }
}

async function start(title, args, uri) {
  if (!vscode.workspace.isTrusted) {
    vscode.window.showWarningMessage("RslPython: trust this folder to run programs.");
    return;
  }
  const program = executable(uri);
  if (!program) {
    reportMissing(true);
    return;
  }
  // A task passes arguments without a shell, so paths need no quoting.
  const task = new vscode.Task(
    { type: "process" },
    vscode.TaskScope.Workspace,
    title,
    "RslPython",
    new vscode.ProcessExecution(program, args, { cwd: projectFolder(uri) }),
    [],
  );
  task.presentationOptions = { focus: true, clear: true, panel: vscode.TaskPanelKind.Dedicated };
  await vscode.tasks.executeTask(task);
}

function check(document, asked) {
  const { uri } = document;
  if (document.languageId !== LANGUAGE || uri.scheme !== "file") return;
  if (!vscode.workspace.isTrusted) return;
  const program = executable(uri);
  if (!program) {
    reportMissing(asked);
    return;
  }
  const key = uri.toString();
  const id = Symbol(key);
  checks.set(key, id);
  const options = { cwd: projectFolder(uri), timeout: 20_000, maxBuffer: 16 * 1024 * 1024 };
  execFile(program, ["--check", uri.fsPath], options, (error, _, stderr) => {
    if (checks.get(key) !== id) return;
    if (error?.code === "ENOENT") {
      reportMissing(asked);
      return;
    }
    const found = parseReport(stderr);
    problems.set(uri, found.map((problem) => toDiagnostic(document, problem)));
    if (error && !found.length) {
      const reason = stderr.trim() || error.message;
      vscode.window.showErrorMessage(`RslPython: the check failed. ${reason}`);
    } else if (asked && !found.length) {
      vscode.window.setStatusBarMessage("$(check) RslPython: no type errors", 4000);
    }
  });
}

function toDiagnostic(document, problem) {
  const line = Math.min(problem.line, document.lineCount) - 1;
  const [start, end] = rangeInLine(document.lineAt(line).text, problem.column, problem.length);
  const severity =
    problem.severity === "warning"
      ? vscode.DiagnosticSeverity.Warning
      : vscode.DiagnosticSeverity.Error;
  const range = new vscode.Range(line, start, line, end);
  const diagnostic = new vscode.Diagnostic(range, problem.message, severity);
  diagnostic.source = LANGUAGE;
  diagnostic.code = problem.code;
  return diagnostic;
}

module.exports = { activate };
