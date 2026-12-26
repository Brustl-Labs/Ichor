import * as fs from 'fs';
import * as path from 'path';
import * as vscode from 'vscode';
import {
  Executable,
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
} from 'vscode-languageclient/node';

let client: LanguageClient | undefined;

function findOnPath(binaryName: string): string | undefined {
  const envPath = process.env.PATH ?? '';
  const exts = process.platform === 'win32' ? ['.exe', '.cmd', '.bat', ''] : [''];
  for (const dir of envPath.split(path.delimiter)) {
    if (!dir) {
      continue;
    }
    for (const ext of exts) {
      const candidate = path.join(dir, binaryName + ext);
      try {
        fs.accessSync(candidate, fs.constants.X_OK);
        return candidate;
      } catch {
        // continue searching PATH
      }
    }
  }
  return undefined;
}

function resolveIchorBinary(): string {
  const config = vscode.workspace.getConfiguration('ichor');
  const configuredPath = (config.get<string>('server.path') ?? '').trim();
  if (configuredPath.length > 0) {
    return configuredPath;
  }

  // Zero-config discovery: check workspace target/release or target/debug first, then PATH
  for (const folder of vscode.workspace.workspaceFolders ?? []) {
    for (const rel of [
      path.join('target', 'release', 'ichor'),
      path.join('target', 'debug', 'ichor'),
    ]) {
      const localBin = path.join(folder.uri.fsPath, rel);
      try {
        fs.accessSync(localBin, fs.constants.X_OK);
        return localBin;
      } catch {
        // continue
      }
    }
  }

  return findOnPath('ichor') ?? 'ichor';
}

async function startClient(context: vscode.ExtensionContext): Promise<void> {
  const config = vscode.workspace.getConfiguration('ichor');
  const extraArgs = config.get<string[]>('server.extraArgs') ?? [];
  const command = resolveIchorBinary();

  const run: Executable = {
    command,
    args: ['lsp', ...extraArgs],
    options: { env: process.env },
  };
  const serverOptions: ServerOptions = { run, debug: run };

  const clientOptions: LanguageClientOptions = {
    documentSelector: [{ scheme: 'file', language: 'ichor' }],
    synchronize: {
      fileEvents: vscode.workspace.createFileSystemWatcher('**/*.ichor'),
    },
  };

  client = new LanguageClient(
    'ichor-lsp',
    'Ichor Language Server',
    serverOptions,
    clientOptions,
  );
  context.subscriptions.push(client);
  await client.start();
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  context.subscriptions.push(
    vscode.commands.registerCommand('ichor.restartServer', async () => {
      if (client) {
        await client.stop();
        client = undefined;
      }
      await startClient(context);
      vscode.window.showInformationMessage('Ichor Language Server restarted.');
    }),
  );

  await startClient(context);
}

export async function deactivate(): Promise<void> {
  if (client) {
    await client.stop();
    client = undefined;
  }
}
