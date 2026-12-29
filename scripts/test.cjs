const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const root = path.resolve(__dirname, '..');
const fixture = path.join(root, 'target', 'regression-fixture');
const env = {
  ...process.env,
  CARGO_BUILD_JOBS: '2',
  CARGO_TARGET_DIR: path.join(root, 'target', 'regression-cargo'),
  SPHINX_TEST_BUILD: path.join(fixture, 'build'),
};
if (!process.argv.includes('--skip-build')) {
  fs.mkdirSync(fixture, { recursive: true });
  for (const name of ['Cargo.toml', 'Cargo.lock']) {
    fs.copyFileSync(path.join(root, name), path.join(fixture, name));
  }
  fs.cpSync(path.join(root, 'src'), path.join(fixture, 'src'), { recursive: true });
  // Tests always compile the public fixture bank, never the operator's config/secrets.
  fs.copyFileSync(path.join(root, 'config.example.toml'), path.join(fixture, 'config.toml'));
  const build = spawnSync('worker-build', ['--dev', '--no-opt', '--out-dir', 'build', '.', '--locked'], {
    cwd: fixture, env, stdio: 'inherit',
  });
  if (build.error) throw build.error;
  if (build.status !== 0) process.exit(build.status || 1);
}
const testArgs = process.argv.slice(2).filter(arg => arg !== '--skip-build');
const result = spawnSync(process.execPath, ['--test', '--test-concurrency=1', ...testArgs, 'tests/regression.cjs'], {
  cwd: root, env, stdio: 'inherit',
});
if (result.error) throw result.error;
process.exit(result.status ?? 1);
