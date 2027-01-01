import * as vscode from "vscode";
import * as cp from "child_process";
import * as path from "path";

interface JsonRpcResponse {
  jsonrpc: string;
  id?: number;
  method?: string;
  params?: any;
  result?: any;
  error?: { code: number; message: string };
}

class StdioLspClient {
  private proc: cp.ChildProcessWithoutNullStreams | null = null;
  private nextId = 1;
  private pending = new Map<number, { resolve: (v: any) => void; reject: (e: any) => void }>();
  private rxBuf = Buffer.alloc(0);
  private diagnostics: vscode.DiagnosticCollection;
  private output: vscode.OutputChannel;
  private semanticLegend = new vscode.SemanticTokensLegend(
    ["variable", "parameter", "function", "type", "enumMember", "decorator", "property"],
    ["caiman.classifiedPii", "caiman.linearResource", "caiman.mutableVar", "caiman.trustBoundary"]
  );

  constructor(
    private readonly binPath: string,
    private readonly rootDir: string,
    diagnostics: vscode.DiagnosticCollection,
    output: vscode.OutputChannel
  ) {
    this.diagnostics = diagnostics;
    this.output = output;
  }

  get legend(): vscode.SemanticTokensLegend {
    return this.semanticLegend;
  }

  async start(auditorMode: boolean, inlayHintsEnabled: boolean): Promise<void> {
    this.proc = cp.spawn(this.binPath, ["lsp", "--stdio", "--root", this.rootDir], {
      cwd: this.rootDir,
      stdio: ["pipe", "pipe", "pipe"]
    });
    this.proc.stdout.on("data", (chunk: Buffer) => this.onStdout(chunk));
    this.proc.stderr.on("data", (chunk: Buffer) => this.output.append(chunk.toString("utf8")));
    this.proc.on("exit", (code) => {
      this.output.appendLine(`caiman lsp exited (${code ?? "signal"})`);
      for (const [, p] of this.pending) {
        p.reject(new Error("LSP exited"));
      }
      this.pending.clear();
    });

    await this.request("initialize", {
      processId: process.pid,
      rootUri: vscode.Uri.file(this.rootDir).toString(),
      initializationOptions: {
        auditorMode,
        inlayHints: { enabled: inlayHintsEnabled }
      },
      capabilities: {}
    });
    this.notify("initialized", {});
  }

  async stop(): Promise<void> {
    if (!this.proc) {
      return;
    }
    try {
      await this.request("shutdown", null);
      this.notify("exit", null);
    } catch {
      // ignore shutdown error
    }
    this.proc.kill();
    this.proc = null;
  }

  notify(method: string, params: any): void {
    this.send({ jsonrpc: "2.0", method, params });
  }

  request(method: string, params: any): Promise<any> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.send({ jsonrpc: "2.0", id, method, params });
    });
  }

  private send(msg: object): void {
    if (!this.proc || !this.proc.stdin.writable) {
      return;
    }
    const body = Buffer.from(JSON.stringify(msg), "utf8");
    const hdr = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "ascii");
    this.proc.stdin.write(Buffer.concat([hdr, body]));
  }

  private onStdout(chunk: Buffer): void {
    this.rxBuf = Buffer.concat([this.rxBuf, chunk]);
    while (true) {
      const sep = this.rxBuf.indexOf("\r\n\r\n");
      if (sep < 0) {
        break;
      }
      const header = this.rxBuf.slice(0, sep).toString("ascii");
      const m = /Content-Length:\s*(\d+)/i.exec(header);
      if (!m) {
        this.rxBuf = this.rxBuf.slice(sep + 4);
        continue;
      }
      const len = parseInt(m[1], 10);
      if (this.rxBuf.length < sep + 4 + len) {
        break;
      }
      const body = this.rxBuf.slice(sep + 4, sep + 4 + len).toString("utf8");
      this.rxBuf = this.rxBuf.slice(sep + 4 + len);
      try {
        const msg = JSON.parse(body) as JsonRpcResponse;
        this.dispatch(msg);
      } catch (err) {
        this.output.appendLine(`LSP JSON error: ${String(err)}`);
      }
    }
  }

  private dispatch(msg: JsonRpcResponse): void {
    if (typeof msg.id === "number") {
      const p = this.pending.get(msg.id);
      if (p) {
        this.pending.delete(msg.id);
        if (msg.error) {
          p.reject(new Error(`${msg.error.code}: ${msg.error.message}`));
        } else {
          p.resolve(msg.result);
        }
      }
      return;
    }
    if (msg.method === "textDocument/publishDiagnostics" && msg.params) {
      const uri = vscode.Uri.parse(msg.params.uri);
      const diags = (msg.params.diagnostics || []).map((d: any) => {
        const range = toVscodeRange(d.range);
        const sev = d.severity === 2 ? vscode.DiagnosticSeverity.Warning : vscode.DiagnosticSeverity.Error;
        const diag = new vscode.Diagnostic(range, d.message || "", sev);
        diag.source = d.source || "caiman";
        if (d.code) {
          diag.code = d.code;
        }
        return diag;
      });
      this.diagnostics.set(uri, diags);
    }
  }
}

function toVscodeRange(r: any): vscode.Range {
  return new vscode.Range(
    new vscode.Position(r.start.line, r.start.character),
    new vscode.Position(r.end.line, r.end.character)
  );
}

function toVscodeLocation(l: any): vscode.Location {
  return new vscode.Location(vscode.Uri.parse(l.uri), toVscodeRange(l.range));
}

function toWorkspaceEdit(we: any): vscode.WorkspaceEdit {
  const edit = new vscode.WorkspaceEdit();
  if (we && we.changes) {
    for (const [uriStr, edits] of Object.entries<any[]>(we.changes)) {
      const uri = vscode.Uri.parse(uriStr);
      for (const e of edits) {
        edit.replace(uri, toVscodeRange(e.range), e.newText);
      }
    }
  }
  return edit;
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const cfg = vscode.workspace.getConfiguration("caiman");
  const binPath = cfg.get<string>("lsp.path", "caiman");
  let auditorMode = cfg.get<boolean>("auditorMode", false);
  const inlayEnabled = cfg.get<boolean>("inlayHints.enabled", true);
  const rootDir = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath || process.cwd();

  const output = vscode.window.createOutputChannel("Caiman");
  const diagnostics = vscode.languages.createDiagnosticCollection("caiman");
  const client = new StdioLspClient(binPath, rootDir, diagnostics, output);
  await client.start(auditorMode, inlayEnabled);

  const selector: vscode.DocumentSelector = { language: "caiman", scheme: "file" };
  const inlayEmitter = new vscode.EventEmitter<void>();
  const lensEmitter = new vscode.EventEmitter<void>();

  for (const doc of vscode.workspace.textDocuments) {
    if (doc.languageId === "caiman") {
      client.notify("textDocument/didOpen", {
        textDocument: { uri: doc.uri.toString(), languageId: "caiman", version: doc.version, text: doc.getText() }
      });
    }
  }

  context.subscriptions.push(
    diagnostics,
    output,
    inlayEmitter,
    lensEmitter,
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (doc.languageId === "caiman") {
        client.notify("textDocument/didOpen", {
          textDocument: { uri: doc.uri.toString(), languageId: "caiman", version: doc.version, text: doc.getText() }
        });
      }
    }),
    vscode.workspace.onDidChangeTextDocument((ev) => {
      if (ev.document.languageId === "caiman") {
        client.notify("textDocument/didChange", {
          textDocument: { uri: ev.document.uri.toString(), version: ev.document.version },
          contentChanges: [{ text: ev.document.getText() }]
        });
        inlayEmitter.fire();
        lensEmitter.fire();
      }
    }),
    vscode.workspace.onDidSaveTextDocument((doc) => {
      if (doc.languageId === "caiman") {
        client.notify("textDocument/didSave", {
          textDocument: { uri: doc.uri.toString() },
          text: doc.getText()
        });
        inlayEmitter.fire();
        lensEmitter.fire();
      }
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => {
      if (doc.languageId === "caiman") {
        client.notify("textDocument/didClose", { textDocument: { uri: doc.uri.toString() } });
      }
    }),
    vscode.languages.registerCompletionItemProvider(
      selector,
      {
        async provideCompletionItems(doc, pos) {
          const res = await client.request("textDocument/completion", {
            textDocument: { uri: doc.uri.toString() },
            position: { line: pos.line, character: pos.character }
          });
          const rawItems = Array.isArray(res) ? res : res?.items || [];
          return rawItems.map((it: any) => {
            const item = new vscode.CompletionItem(it.label, it.kind || vscode.CompletionItemKind.Text);
            item.detail = it.detail;
            item.sortText = it.sortText;
            if (it.documentation) {
              item.documentation = new vscode.MarkdownString(
                typeof it.documentation === "string" ? it.documentation : it.documentation.value
              );
            }
            if (it.textEdit) {
              item.range = toVscodeRange(it.textEdit.range);
              item.insertText =
                it.insertTextFormat === 2
                  ? new vscode.SnippetString(it.textEdit.newText)
                  : it.textEdit.newText;
            } else if (it.insertText) {
              item.insertText =
                it.insertTextFormat === 2 ? new vscode.SnippetString(it.insertText) : it.insertText;
            }
            if (Array.isArray(it.additionalTextEdits)) {
              item.additionalTextEdits = it.additionalTextEdits.map((e: any) =>
                vscode.TextEdit.replace(toVscodeRange(e.range), e.newText)
              );
            }
            return item;
          });
        }
      },
      ".",
      ":",
      ","
    ),
    vscode.languages.registerHoverProvider(selector, {
      async provideHover(doc, pos) {
        const res = await client.request("textDocument/hover", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character }
        });
        if (!res || !res.contents) {
          return null;
        }
        const val = typeof res.contents === "string" ? res.contents : res.contents.value;
        return new vscode.Hover(new vscode.MarkdownString(val), res.range ? toVscodeRange(res.range) : undefined);
      }
    }),
    vscode.languages.registerSignatureHelpProvider(
      selector,
      {
        async provideSignatureHelp(doc, pos) {
          const res = await client.request("textDocument/signatureHelp", {
            textDocument: { uri: doc.uri.toString() },
            position: { line: pos.line, character: pos.character }
          });
          if (!res || !Array.isArray(res.signatures)) {
            return null;
          }
          const help = new vscode.SignatureHelp();
          help.activeSignature = res.activeSignature || 0;
          help.activeParameter = res.activeParameter || 0;
          help.signatures = res.signatures.map((s: any) => {
            const sig = new vscode.SignatureInformation(s.label);
            sig.parameters = (s.parameters || []).map((p: any) => new vscode.ParameterInformation(p.label));
            return sig;
          });
          return help;
        }
      },
      "(",
      ","
    ),
    vscode.languages.registerDefinitionProvider(selector, {
      async provideDefinition(doc, pos) {
        const res = await client.request("textDocument/definition", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character }
        });
        return (res || []).map(toVscodeLocation);
      }
    }),
    vscode.languages.registerTypeDefinitionProvider(selector, {
      async provideTypeDefinition(doc, pos) {
        const res = await client.request("textDocument/typeDefinition", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character }
        });
        return (res || []).map(toVscodeLocation);
      }
    }),
    vscode.languages.registerImplementationProvider(selector, {
      async provideImplementation(doc, pos) {
        const res = await client.request("textDocument/implementation", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character }
        });
        return (res || []).map(toVscodeLocation);
      }
    }),
    vscode.languages.registerReferenceProvider(selector, {
      async provideReferences(doc, pos, ctx) {
        const res = await client.request("textDocument/references", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
          context: { includeDeclaration: ctx.includeDeclaration }
        });
        return (res || []).map(toVscodeLocation);
      }
    }),
    vscode.languages.registerRenameProvider(selector, {
      async prepareRename(doc, pos) {
        const res = await client.request("textDocument/prepareRename", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character }
        });
        return toVscodeRange(res.range);
      },
      async provideRenameEdits(doc, pos, newName) {
        const res = await client.request("textDocument/rename", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
          newName
        });
        return toWorkspaceEdit(res);
      }
    }),
    vscode.languages.registerDocumentFormattingEditProvider(selector, {
      async provideDocumentFormattingEdits(doc) {
        const res = await client.request("textDocument/formatting", {
          textDocument: { uri: doc.uri.toString() },
          options: { tabSize: 4, insertSpaces: true }
        });
        return (res || []).map((e: any) => vscode.TextEdit.replace(toVscodeRange(e.range), e.newText));
      }
    }),
    vscode.languages.registerCodeActionsProvider(selector, {
      async provideCodeActions(doc, range, ctx) {
        const res = await client.request("textDocument/codeAction", {
          textDocument: { uri: doc.uri.toString() },
          range: {
            start: { line: range.start.line, character: range.start.character },
            end: { line: range.end.line, character: range.end.character }
          },
          context: {
            diagnostics: ctx.diagnostics.map((d) => ({
              range: {
                start: { line: d.range.start.line, character: d.range.start.character },
                end: { line: d.range.end.line, character: d.range.end.character }
              },
              code: d.code,
              message: d.message
            }))
          }
        });
        return (res || []).map((a: any) => {
          const act = new vscode.CodeAction(a.title, vscode.CodeActionKind.QuickFix);
          if (a.edit) {
            act.edit = toWorkspaceEdit(a.edit);
          }
          return act;
        });
      }
    }),
    vscode.languages.registerInlayHintsProvider(selector, {
      onDidChangeInlayHints: inlayEmitter.event,
      async provideInlayHints(doc, range) {
        const res = await client.request("textDocument/inlayHint", {
          textDocument: { uri: doc.uri.toString() },
          range: {
            start: { line: range.start.line, character: range.start.character },
            end: { line: range.end.line, character: range.end.character }
          }
        });
        return (res || []).map((h: any) => {
          const hint = new vscode.InlayHint(
            new vscode.Position(h.position.line, h.position.character),
            h.label,
            h.kind === 1 ? vscode.InlayHintKind.Type : vscode.InlayHintKind.Parameter
          );
          if (h.tooltip) {
            hint.tooltip = h.tooltip;
          }
          return hint;
        });
      }
    }),
    vscode.languages.registerDocumentSemanticTokensProvider(
      selector,
      {
        async provideDocumentSemanticTokens(doc) {
          const res = await client.request("textDocument/semanticTokens/full", {
            textDocument: { uri: doc.uri.toString() }
          });
          return new vscode.SemanticTokens(new Uint32Array(res?.data || []));
        }
      },
      client.legend
    ),
    vscode.languages.registerCodeLensProvider(selector, {
      onDidChangeCodeLenses: lensEmitter.event,
      async provideCodeLenses(doc) {
        const res = await client.request("textDocument/codeLens", {
          textDocument: { uri: doc.uri.toString() }
        });
        return (res || []).map((l: any) => {
          const lens = new vscode.CodeLens(toVscodeRange(l.range));
          if (l.command) {
            lens.command = {
              title: l.command.title,
              command: l.command.command,
              arguments: l.command.arguments || []
            };
          }
          return lens;
        });
      }
    }),
    vscode.commands.registerCommand("caiman.toggleAuditorMode", async () => {
      auditorMode = !auditorMode;
      await client.request("caiman/setAuditorMode", { enabled: auditorMode });
      inlayEmitter.fire();
      lensEmitter.fire();
      vscode.window.setStatusBarMessage(
        `Caiman Auditor X-Ray: ${auditorMode ? "ON" : "OFF"}`,
        2500
      );
    }),
    vscode.commands.registerCommand("caiman.showAuditSummary", async (uriStr?: string) => {
      const target = uriStr
        ? vscode.Uri.parse(uriStr).fsPath
        : vscode.window.activeTextEditor?.document.uri.fsPath;
      if (!target) {
        return;
      }
      const proc = cp.spawnSync(binPath, ["--audit", "--json", target], {
        cwd: path.dirname(target),
        encoding: "utf8"
      });
      output.clear();
      output.appendLine(proc.stdout || proc.stderr || "");
      output.show(true);
    }),
    vscode.commands.registerCommand("caiman.runTestSeeded", async (uriStr?: string, _name?: string, seed?: string) => {
      const target = uriStr
        ? vscode.Uri.parse(uriStr).fsPath
        : vscode.window.activeTextEditor?.document.uri.fsPath;
      if (!target) {
        return;
      }
      const term = vscode.window.createTerminal("Caiman Test");
      term.show();
      term.sendText(`${binPath} test --seed ${seed || "42"} "${target}"`);
    }),
    vscode.commands.registerCommand("caiman.runBench", async (uriStr?: string) => {
      const target = uriStr
        ? vscode.Uri.parse(uriStr).fsPath
        : vscode.window.activeTextEditor?.document.uri.fsPath;
      if (!target) {
        return;
      }
      const term = vscode.window.createTerminal("Caiman Bench");
      term.show();
      term.sendText(`${binPath} bench "${target}"`);
    }),
    {
      dispose: () => {
        void client.stop();
      }
    }
  );
}

export function deactivate(): void {}
