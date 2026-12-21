#!/usr/bin/env python3
"""Private LSP recipe. Raw command logs stay private; only a strict receipt leaves."""
from __future__ import annotations

import argparse
import importlib.util
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

_spec = importlib.util.spec_from_file_location('lsp_release', Path(__file__).with_name('publish_lsp_release.py'))
pub = importlib.util.module_from_spec(_spec); _spec.loader.exec_module(pub)
CROSS_REV = '29d00c7803f221f1b3f35e561b03792368fb8339'
LANES = ('qualify', 'x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl', 'macos')


def execute(argv, name, root, logs, records, env, timeout=5400):
    """Run a real command, retaining its output privately even on failure."""
    path = logs / (name + '.log')
    with path.open('xb') as output:
        try:
            status = subprocess.run(argv, cwd=root, env=env, stdout=output,
                                    stderr=subprocess.STDOUT, timeout=timeout, check=False).returncode
        except subprocess.TimeoutExpired:
            output.write(b'Command timed out.\n')
            status = 124
        except OSError as error:
            output.write(str(error).encode('utf-8', errors='replace'))
            status = 127
    records.append({'name': name, 'exitCode': status, 'logSha256': pub.digest(path)})
    if status:
        raise ValueError('LSP_PRIVATE_COMMAND_FAILED')
    return path.read_text(encoding='utf-8', errors='replace').strip()


def stage(source, output, name):
    if name not in pub.RAW_ASSETS or source.is_symlink() or not source.is_file() or not 0 < source.stat().st_size <= 128*1024*1024:
        raise ValueError('LSP_BINARY_REJECTED')
    destination = output / name
    with source.open('rb') as src, destination.open('xb') as dest:
        shutil.copyfileobj(src, dest)
    destination.chmod(0o755)


def build(root, lane, source, tag, output, work):
    if lane not in LANES or output.exists() or output.is_symlink() or work.exists() or work.is_symlink():
        raise ValueError('LSP_LANE_PATH_REJECTED')
    identity = pub.source_identity(root, tag, source)
    if identity['repository'] != 'https://git.terraphim.cloud/terraphim/terraphim-ai':
        raise ValueError('LSP_PRIVATE_SOURCE_REQUIRED')
    work.mkdir(parents=True, mode=0o700); output.mkdir(parents=True, mode=0o700)
    logs = work / 'logs'; logs.mkdir(mode=0o700)
    env = dict(os.environ)
    env.update(CARGO_HOME=str(work/'cargo'), CARGO_TARGET_DIR=str(work/'target'), RUSTC_WRAPPER='',
               RUSTC_WORKSPACE_WRAPPER='', CARGO_TERM_COLOR='never', CARGO_NET_GIT_FETCH_WITH_CLI='true')
    # Private child commands have no GitHub publication token.
    env.pop('GH_TOKEN', None); env.pop('GITHUB_TOKEN', None)
    for name in ('cargo', 'target'): (work/name).mkdir(mode=0o700)
    toolchain = pub.toolchain(root); version = pub.version(root); records = []
    result = {'schema': 1, 'lane': lane, 'status': 'FAIL', 'sourceCommit': source, 'sourceTag': tag,
              'version': version, 'toolchain': toolchain, 'recipeSha256': pub.digest(Path(__file__)),
              'signing': 'unsigned' if lane == 'macos' else 'not-applicable', 'commands': records, 'assets': []}
    def run(name, *argv): return execute(list(argv), name, root, logs, records, env)
    def rust(name, *argv): return run(name, 'rustup', 'run', toolchain, *argv)
    try:
        install = ['rustup', 'toolchain', 'install', toolchain, '--profile', 'minimal']
        if lane == 'qualify': install += ['--component', 'rustfmt', '--component', 'clippy']
        elif lane == 'macos': install += ['--target', 'aarch64-apple-darwin', '--target', 'x86_64-apple-darwin']
        else: install += ['--target', lane]
        if lane == 'qualify':
            run('recipe-tests', sys.executable, '-m', 'unittest', 'tests.lsp_build_lane_test')
        run('install-toolchain', *install)
        if lane == 'qualify':
            for name, command in zip(('fmt', 'clippy', 'test'), pub.COMMANDS): rust(name, *command)
        else:
            cross = lane.endswith('musl')
            if cross:
                rust('install-cross', 'cargo', 'install', 'cross', '--locked', '--git', 'https://github.com/cross-rs/cross',
                     '--rev', CROSS_REV, '--root', str(work/'cross'))
            rust('fetch', 'cargo', 'fetch', '--locked')
            # Dependencies are frozen and fetched; offline builds need no Git or
            # registry credential, including cross container execution.
            build_env = {k: env.pop(k) for k in ('GITEA_LSP_SOURCE_TOKEN', 'CARGO_REGISTRIES_TERRAPHIM_TOKEN', 'GIT_ASKPASS') if k in env}
            if lane == 'macos':
                for suffix, target in (('arm64', 'aarch64-apple-darwin'), ('x86_64', 'x86_64-apple-darwin')):
                    rust('build-' + suffix, 'cargo', 'build', '--release', '--locked', '--offline', '--target', target,
                         '-p', 'terraphim_lsp', '--bin', 'terraphim-lsp')
                    stage(work/'target'/target/'release/terraphim-lsp', output, 'terraphim-lsp-' + target)
                universal = output/'terraphim-lsp-universal-apple-darwin'
                run('lipo', 'lipo', '-create', str(output/'terraphim-lsp-aarch64-apple-darwin'),
                    str(output/'terraphim-lsp-x86_64-apple-darwin'), '-output', str(universal))
                universal.chmod(0o755)
                for suffix, target, arches in (('arm64', 'aarch64-apple-darwin', {'arm64'}),
                                               ('x86_64', 'x86_64-apple-darwin', {'x86_64'}),
                                               ('universal', 'universal-apple-darwin', {'arm64', 'x86_64'})):
                    if set(run('architecture-' + suffix, 'lipo', '-archs', str(output/('terraphim-lsp-' + target))).split()) != arches:
                        raise ValueError('LSP_ARCHITECTURE_MISMATCH')
                native = 'aarch64' if platform.machine() in ('arm64', 'aarch64') else 'x86_64'
                for suffix, path in (('native', output/f'terraphim-lsp-{native}-apple-darwin'), ('universal', universal)):
                    if run('version-' + suffix, str(path), '--version') != 'terraphim-lsp ' + version:
                        raise ValueError('LSP_VERSION_MISMATCH')
            else:
                command = str(work/'cross/bin/cross') if cross else 'cargo'
                rust('build', command, 'build', '--release', '--locked', '--offline', '--target', lane,
                     '-p', 'terraphim_lsp', '--bin', 'terraphim-lsp')
                binary = work/'target'/lane/'release/terraphim-lsp'
                expected_arch = 'aarch64' if lane.startswith('aarch64') else 'x86-64'
                if expected_arch not in run('architecture', 'file', str(binary)):
                    raise ValueError('LSP_ARCHITECTURE_MISMATCH')
                if lane.startswith('x86_64') and run('version', str(binary), '--version') != 'terraphim-lsp ' + version:
                    raise ValueError('LSP_VERSION_MISMATCH')
                stage(binary, output, 'terraphim-lsp-' + lane)
            env.update(build_env)
        pub.source_identity(root, tag, source)
        result['assets'] = pub.asset_records(sorted(output.iterdir()))
        result['status'] = 'PASS'
        pub.write_new(output/'lane.json', result)
    finally:
        # Raw failure diagnostics and this record are retained in private work,
        # never uploaded by the public control workflow.
        pub.write_new(work/'private-receipt.json', result)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, required=True); parser.add_argument('--lane', choices=LANES, required=True)
    parser.add_argument('--source', required=True); parser.add_argument('--tag', required=True)
    parser.add_argument('--output', type=Path, required=True); parser.add_argument('--private-work', type=Path, required=True)
    args = parser.parse_args()
    try:
        build(args.root, args.lane, args.source, args.tag, args.output, args.private_work)
        return 0
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError):
        print('LSP_BUILD_LANE_FAILED', file=sys.stderr)
        return 1


if __name__ == '__main__': sys.exit(main())
