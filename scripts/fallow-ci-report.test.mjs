import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import process from 'node:process';
import { fileURLToPath, URL } from 'node:url';
import test from 'node:test';
import assert from 'node:assert/strict';
import { classifyAudit, summarize } from './fallow-ci-report.mjs';

const base = 'a'.repeat(40);
const head = 'b'.repeat(40);
const sample = verdict => ({
  kind: 'audit', command: 'audit', schema_version: 15, version: '3.59.1', verdict,
  changed_files_count: 2, base_ref: base, head_sha: head.slice(0, 7),
  attribution: {
    gate: 'new-only',
    dead_code_introduced: 0, dead_code_inherited: 12,
    complexity_introduced: 0, complexity_inherited: 3,
    duplication_introduced: 0, duplication_inherited: 5,
    complexity_worsened: 1, diff_risk_introduced: 0,
  },
  gate_outcomes: { 'audit-verdict': { status: verdict, enforced: true } },
});

const v4Sample = (verdict = 'pass', changedFiles = 2) => {
  const deadCode = verdict === 'fail' ? 1 : 0;
  const complexity = verdict === 'warn' ? 1 : 0;
  const total = deadCode + complexity;
  return {
    kind: 'audit', protocol_version: 1, schema_version: 1, version: '4.0.1', command: 'audit',
    verdict, exit_code: verdict === 'fail' ? 1 : 0, changed_files_count: changedFiles,
    base_ref: base, head_sha: head.slice(0, 7), elapsed_ms: 10,
    summary: {
      dead_code_findings: deadCode, dead_code_has_errors: deadCode > 0,
      complexity_findings: complexity, duplication_clone_groups: 0,
      invalid_suppression_marker_findings: 0, invalid_threshold_override_findings: 0,
      total_findings: total, by_rule: total ? { 'audit-fixture': total } : {},
    },
    attribution: {
      gate: 'new-only', worsened: 'warn',
      dead_code_introduced: deadCode, dead_code_inherited: 0,
      complexity_introduced: 0, complexity_inherited: complexity, complexity_worsened: complexity,
      duplication_introduced: 0, duplication_inherited: 0,
      invalid_suppression_marker_introduced: 0, invalid_suppression_marker_inherited: 0,
      invalid_threshold_override_introduced: 0, invalid_threshold_override_inherited: 0,
      styling_introduced: 0, styling_inherited: 0, duplication_demoted: 0, diff_risk_introduced: 0,
    },
    gate_outcomes: { 'audit-verdict': { status: verdict, enforced: true } },
    ...(changedFiles === 0 ? {} : {
      dead_code: {
        schema_version: 1, total_findings: deadCode, summary: { total_findings: deadCode },
        findings: deadCode ? [{ rule: 'unused-file', details: { introduced: true, path: 'src/unused.js' } }] : [],
      },
      duplication: { schema_version: 1, summary: { total_findings: 0 }, stats: { clone_groups: 0 }, findings: [] },
      health: { schema_version: 1, summary: { total_findings: complexity }, findings: [] },
      architecture: { schema_version: 1, total_findings: 0, summary: { total_findings: 0 }, findings: [] },
    }),
  };
};

test('Fallow 4 changed-file zero-delta reports require and accept measured zero counts', () => {
  const report = v4Sample();
  assert.equal(classifyAudit(report, 0, base, head).label, 'Clean');
  for (const section of ['dead_code', 'duplication', 'health', 'architecture']) {
    assert.equal(report[section].schema_version, 1);
  }
  for (const [field, value] of Object.entries({
    dead_code_findings: 0, complexity_findings: 0, duplication_clone_groups: 0,
    invalid_suppression_marker_findings: 0, invalid_threshold_override_findings: 0, total_findings: 0,
  })) assert.equal(report.summary[field], value);

  const missingCount = v4Sample();
  delete missingCount.summary.complexity_findings;
  assert.equal(classifyAudit(missingCount, 0, base, head).exit, 2);

  const missingAnalysis = v4Sample();
  delete missingAnalysis.health;
  assert.equal(classifyAudit(missingAnalysis, 0, base, head).exit, 2);
  const wrongSectionSchema = v4Sample();
  wrongSectionSchema.dead_code.schema_version = 2;
  assert.equal(classifyAudit(wrongSectionSchema, 0, base, head).exit, 2);
  const skippedAnalysis = v4Sample();
  skippedAnalysis.summary.complexity_skipped = true;
  assert.equal(classifyAudit(skippedAnalysis, 0, base, head).exit, 2);
});

test('Fallow 4 zero-changed-file reports use the no-analysis envelope', () => {
  const report = v4Sample('pass', 0);
  assert.equal(classifyAudit(report, 0, base, head).label, 'Clean');
  assert.equal(Object.hasOwn(report, 'health'), false);
  assert.equal(Object.hasOwn(report, 'dead_code'), false);
  report.summary.total_findings = 1;
  assert.equal(classifyAudit(report, 0, base, head).exit, 2);
});

test('Fallow 4 validates exact version, report exit code and all required attribution counts', () => {
  const report = v4Sample('warn');
  assert.equal(classifyAudit(report, 0, base, head).label, 'Warnings');
  assert.equal(classifyAudit({ ...report, version: '4.0.2' }, 0, base, head).exit, 2);
  assert.equal(classifyAudit({ ...report, exit_code: 1 }, 0, base, head).exit, 2);
  const missingAttribution = v4Sample();
  delete missingAttribution.attribution.invalid_threshold_override_inherited;
  assert.equal(classifyAudit(missingAttribution, 0, base, head).exit, 2);
});

test('Fallow 4 rejects a degraded analysis diagnostic regardless of severity', () => {
  const report = v4Sample();
  report.workspace_diagnostics = [{ kind: 'source-parse-degraded', severity: 'info', degrades_analysis: true }];
  assert.equal(classifyAudit(report, 0, base, head).exit, 2);
});

test('clean, warnings and introduced findings are distinct advisory outcomes', () => {
  for (const [verdict, status, label] of [['pass', 0, 'Clean'], ['warn', 0, 'Warnings'], ['fail', 1, 'Introduced findings']]) {
    const result = classifyAudit(sample(verdict), status, base, head);
    assert.equal(result.label, label);
    assert.equal(result.exit, 0);
    assert.match(summarize(result), /Dead code \| 0 \| 12/);
  }
});

test('runner errors, malformed/missing reports and mismatched verdicts fail visibly', () => {
  for (const [report, status, actualBase, actualHead] of [
    [sample('pass'), 2, base, head],
    [sample('pass'), 127, base, head],
    [undefined, 0, base, head],
    [{ verdict: 'pass' }, 0, base, head],
    [{ ...sample('pass'), schema_version: 16 }, 0, base, head],
    [sample('pass'), 1, base, head],
    [sample('fail'), 0, base, head],
    [sample('pass'), 0, 'c'.repeat(40), head],
    [sample('pass'), 0, base, 'c'.repeat(40)],
    [{ ...sample('pass'), attribution: { gate: 'all' } }, 0, base, head],
    [{ ...sample('pass'), attribution: { gate: 'new-only' } }, 0, base, head],
    [{ ...sample('pass'), attribution: undefined }, 0, base, head],
    [{ ...sample('pass'), attribution: null }, 0, base, head],
    [{ ...sample('pass'), attribution: [] }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: [] }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: null }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: { 'audit-verdict': { status: 'pass', enforced: true }, extra: null } }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: { 'audit-verdict': { status: 'pass', enforced: true }, extra: {} } }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: { 'audit-verdict': { status: 'pass', enforced: true }, extra: { status: 'mystery', enforced: true } } }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: { 'audit-verdict': { status: 'pass', enforced: true }, extra: { status: 'pass', enforced: 'false' } } }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: { 'audit-verdict': { status: 'pass', enforced: true }, parse: { status: 'fail', enforced: true } } }, 0, base, head],
    [{ ...sample('pass'), gate_outcomes: { 'audit-verdict': { status: 'pass', enforced: true }, parse: { status: 'skipped', enforced: true } } }, 0, base, head],
  ]) {
    const result = classifyAudit(report, status, actualBase, actualHead);
    assert.equal(result.exit, 2);
    assert.equal(result.label, 'Audit execution error');
  }
});

test('optional styling is shown as not reported, independently of a measured zero', () => {
  const report = sample('pass');
  assert.match(summarize(classifyAudit(report, 0, base, head)), /Styling \| Not reported \| Not reported/);
  report.attribution.styling_introduced = 0;
  assert.match(summarize(classifyAudit(report, 0, base, head)), /Styling \| 0 \| Not reported/);
});

test('known optional gate statuses permit explicitly unenforced or skipped outcomes', () => {
  const report = sample('pass');
  report.gate_outcomes.extra = { status: 'fail', enforced: false };
  report.gate_outcomes.skipped = { status: 'skipped', enforced: false };
  assert.equal(classifyAudit(report, 0, base, head).label, 'Clean');
});

test('degrading analysis diagnostics fail closed without blocking informational diagnostics', () => {
  const report = sample('pass');
  report.dead_code = { workspace_diagnostics: [{ kind: 'boundaries-not-configured' }] };
  assert.equal(classifyAudit(report, 0, base, head).exit, 0);
  report.dead_code.workspace_diagnostics.push({ kind: 'source-parse-degraded', degrades_analysis: true });
  assert.equal(classifyAudit(report, 0, base, head).exit, 2);
});

test('CLI keeps verdict on summary write failure and isolates raw JSON from workflow commands', () => {
  const dir = mkdtempSync(join(tmpdir(), 'fallow-ci-report-'));
  const script = fileURLToPath(new URL('./fallow-ci-report.mjs', import.meta.url));
  try {
    // Real checkout, so the abbreviated SHA must uniquely resolve.
    const currentHead = execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
    const path = join(dir, 'audit.json');
    const report = { ...sample('pass'), base_ref: currentHead, head_sha: currentHead.slice(0, 7),
      details: '##[error]untrusted diagnostic\n::error::untrusted diagnostic' };
    writeFileSync(path, JSON.stringify(report));
    // A directory cannot be appended to as a file, reliably including as root.
    const run = spawnSync(process.execPath, [script, path, '0', currentHead, currentHead], {
      encoding: 'utf8', env: { ...process.env, GITHUB_STEP_SUMMARY: dir },
    });
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /## Fallow: Clean/);
    assert.match(run.stdout, /::warning::Could not write Fallow job summary/);
    const stop = run.stdout.match(/::stop-commands::([0-9a-f-]+)\n/);
    assert.ok(stop);
    const jsonStart = stop.index + stop[0].length;
    const resume = run.stdout.indexOf('\n::' + stop[1] + '::', jsonStart);
    assert.ok(resume > jsonStart);
    assert.match(run.stdout.slice(jsonStart, resume), /untrusted diagnostic/);

    const error = spawnSync(process.execPath, [script, path, '2', currentHead, currentHead], {
      encoding: 'utf8', env: { ...process.env, GITHUB_STEP_SUMMARY: dir },
    });
    assert.equal(error.status, 2, error.stderr);
    assert.match(error.stdout, /## Fallow: Audit execution error/);
    assert.match(error.stdout, /::error::Fallow exited with status 2/);

    // A matching prefix for a fictitious commit must not be considered valid.
    report.base_ref = base;
    report.head_sha = head.slice(0, 7);
    writeFileSync(path, JSON.stringify(report));
    const unresolved = spawnSync(process.execPath, [script, path, '0', base, head], { encoding: 'utf8', env: { ...process.env, GITHUB_STEP_SUMMARY: dir } });
    assert.equal(unresolved.status, 2);
    assert.match(unresolved.stdout, /does not uniquely resolve/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});


test('CLI logs captured tool diagnostics with workflow commands disabled', () => {
  const dir = mkdtempSync(join(tmpdir(), 'fallow-ci-diag-'));
  const script = fileURLToPath(new URL('./fallow-ci-report.mjs', import.meta.url));
  const currentHead = execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
  const input = join(dir, 'audit.json');
  const output = join(dir, 'artifact.json');
  const diagnostics = join(dir, 'stderr.txt');
  const env = { ...process.env, GITHUB_STEP_SUMMARY: join(dir, 'test-summary.md') };
  try {
    writeFileSync(input, JSON.stringify({ ...sample('pass'), base_ref: currentHead, head_sha: currentHead.slice(0, 7) }));
    const rawInput = readFileSync(input, 'utf8');
    writeFileSync(diagnostics, 'some message\n::error::untrusted diagnostic\n');
    const run = spawnSync(process.execPath, [script, input, '0', currentHead, currentHead, output, diagnostics], { encoding: 'utf8', env });
    assert.equal(run.status, 0);
    assert.equal(readFileSync(output, 'utf8'), rawInput);
    const stop = run.stdout.match(/::stop-commands::([0-9a-f-]+)\n/);
    assert.ok(stop);
    const diagStart = stop.index + stop[0].length;
    const resume = run.stdout.indexOf('\n::' + stop[1] + '::', diagStart);
    assert.ok(resume > diagStart);
    assert.match(run.stdout.slice(diagStart, resume), /::error::untrusted diagnostic/);
    assert.doesNotMatch(run.stdout.slice(0, stop.index), /::error::untrusted diagnostic/);
    assert.doesNotMatch(run.stdout.slice(resume), /::error::untrusted diagnostic/);
    const missing = spawnSync(process.execPath, [script, input, '0', currentHead, currentHead, join(dir, 'missing-output.json'), join(dir, 'missing-stderr')], { encoding: 'utf8', env });
    assert.equal(missing.status, 2);
    assert.equal(existsSync(join(dir, 'missing-output.json')), false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('raw Fallow reports are retained byte-for-byte with complete true attribution', () => {
  const dir = mkdtempSync(join(tmpdir(), 'fallow-ci-raw-'));
  const script = fileURLToPath(new URL('./fallow-ci-report.mjs', import.meta.url));
  const currentHead = execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
  const input = join(dir, 'audit.json');
  const output = join(dir, 'validated-report.json');
  const diagnostics = join(dir, 'stderr.txt');
  const env = { ...process.env, GITHUB_STEP_SUMMARY: join(dir, 'summary.md') };
  try {
    const report = { ...v4Sample('warn'), base_ref: currentHead, head_sha: currentHead.slice(0, 7) };
    const raw = JSON.stringify(report, null, 2) + '\n';
    writeFileSync(input, raw);
    writeFileSync(diagnostics, '');
    const run = spawnSync(process.execPath, [script, input, '0', currentHead, currentHead, output, diagnostics], { encoding: 'utf8', env });
    assert.equal(run.status, 0, run.stderr + run.stdout);
    assert.equal(readFileSync(output, 'utf8'), raw);
    const retained = JSON.parse(readFileSync(output, 'utf8'));
    assert.equal(retained.version, '4.0.1');
    assert.equal(retained.attribution.complexity_worsened, 1);
    assert.match(summarize(classifyAudit(report, 0, currentHead, currentHead)), /Worsened complexity: 1/);
    assert.equal(spawnSync(process.execPath, [script, input, '0', currentHead, currentHead, output, diagnostics], { encoding: 'utf8', env }).status, 2);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('real locked Fallow audits verify verdicts and expose changed attribution in a disposable Git fixture', () => {
  const dir = mkdtempSync(join(tmpdir(), 'fallow-ci-real-'));
  const artifacts = mkdtempSync(join(tmpdir(), 'fallow-ci-real-artifacts-'));
  const script = fileURLToPath(new URL('./fallow-ci-report.mjs', import.meta.url));
  const fallows = [
    { name: 'v4', executable: fileURLToPath(new URL('../node_modules/fallow/bin/fallow', import.meta.url)), version: '4.0.1' },
    { name: 'legacy-v3', executable: fileURLToPath(new URL('../node_modules/fallow-legacy/bin/fallow', import.meta.url)), version: '3.59.1' },
  ];
  const git = (...args) => execFileSync('git', args, { cwd: dir, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  const path = name => join(dir, name);
  const env = { ...process.env, GITHUB_STEP_SUMMARY: join(artifacts, 'summary.md') };
  const existing = [
    'function choose(x) {',
    ...Array.from({ length: 4 }, (_, i) => '  if (x === ' + i + ') return ' + i + ';'),
    '  return -1;',
    '}',
    'console.log(choose(Number(process.argv[2])));',
    '',
  ].join('\n');
  const commit = (name, source) => {
    writeFileSync(path('src/index.js'), source);
    git('add', 'src');
    git('commit', '-m', name);
    return git('rev-parse', 'HEAD');
  };
  const audit = (fallow, ref) => spawnSync(process.execPath,
    [fallow.executable, 'audit', '--base', ref, '--gate', 'new-only', '--format', 'json'], { cwd: dir, encoding: 'utf8', env });
  const runReporter = (input, status, baseRef, headRef, artifact) =>
    spawnSync(process.execPath, [script, input, String(status), baseRef, headRef, artifact], { cwd: dir, encoding: 'utf8', env });
  try {
    git('init', '-q');
    git('config', 'user.email', 'test@example.test');
    git('config', 'user.name', 'Fallow fixture');
    mkdirSync(path('src'));
    mkdirSync(path('node_modules')); // no fixture dependencies
    writeFileSync(path('package.json'), JSON.stringify({ name: 'audit-fixture', private: true, type: 'module', main: 'src/index.js' }));
    writeFileSync(path('.fallowrc.json'), JSON.stringify({ entry: ['src/index.js'], health: { maxCognitive: 3, maxCyclomatic: 3 } }));
    git('add', 'package.json', '.fallowrc.json');
    const baseRef = commit('base', existing);

    const zeroDeltaRun = audit(fallows[0], baseRef);
    assert.equal(zeroDeltaRun.status, 0, 'v4 zero-delta audit: ' + zeroDeltaRun.stderr);
    const zeroDeltaReport = JSON.parse(zeroDeltaRun.stdout);
    assert.equal(zeroDeltaReport.version, '4.0.1');
    assert.equal(zeroDeltaReport.changed_files_count, 0);
    assert.equal(zeroDeltaReport.summary.total_findings, 0);
    for (const section of ['dead_code', 'duplication', 'health', 'architecture']) {
      assert.equal(Object.hasOwn(zeroDeltaReport, section), false, 'v4 zero-delta report omits ' + section);
    }
    const zeroDeltaInput = join(artifacts, 'zero-delta-v4.json');
    const zeroDeltaArtifact = join(artifacts, 'zero-delta-v4-artifact.json');
    writeFileSync(zeroDeltaInput, zeroDeltaRun.stdout);
    const zeroDeltaClassified = runReporter(zeroDeltaInput, zeroDeltaRun.status, baseRef, baseRef, zeroDeltaArtifact);
    assert.equal(zeroDeltaClassified.status, 0, zeroDeltaClassified.stderr + zeroDeltaClassified.stdout);
    assert.equal(readFileSync(zeroDeltaArtifact, 'utf8'), zeroDeltaRun.stdout);

    const cases = [
      { label: 'clean', expected: 'pass', status: 0, source: existing.replace('console.log', 'console.info') },
      { label: 'warn', expected: 'warn', status: 0, source: existing.replace('  return -1;', '  if (x === 4) return 4;\n  return -1;') },
      { label: 'fail', expected: 'fail', status: 1, source: existing, orphan: true },
    ];
    for (const fixture of cases) {
      const parity = [];
      for (const fallow of fallows) {
        git('checkout', '--detach', baseRef);
        rmSync(path('src/unused.js'), { force: true });
        if (fixture.orphan) writeFileSync(path('src/unused.js'), 'export const unused = 1;\n');
        const headRef = commit(fixture.label + '-' + fallow.name, fixture.source);
        const run = audit(fallow, baseRef);
        assert.equal(run.status, fixture.status, fallow.name + ': ' + run.stderr);
        const report = JSON.parse(run.stdout);
        assert.equal(report.verdict, fixture.expected);
        assert.equal(report.version, fallow.version);
        const input = join(artifacts, fixture.label + '-' + fallow.name + '.json');
        const output = join(artifacts, fixture.label + '-' + fallow.name + '-artifact.json');
        writeFileSync(input, run.stdout);
        const classified = runReporter(input, run.status, baseRef, headRef, output);
        assert.equal(classified.status, 0, classified.stderr + classified.stdout);
        const retained = JSON.parse(readFileSync(output, 'utf8'));
        assert.equal(readFileSync(output, 'utf8'), run.stdout);
        assert.equal(retained.verdict, fixture.expected);
        assert.equal(retained.base_ref, baseRef);
        assert.ok(headRef.startsWith(retained.head_sha));
        parity.push({
          version: fallow.version,
          verdict: report.verdict,
          changed_files_count: report.changed_files_count,
          dead_code_introduced: report.attribution.dead_code_introduced,
          complexity_introduced: report.attribution.complexity_introduced,
          complexity_worsened: report.attribution.complexity_worsened ?? 0,
          duplication_introduced: report.attribution.duplication_introduced,
        });
        // Retention errors fail even when the underlying audit is valid.
        assert.equal(runReporter(input, run.status, baseRef, headRef, output).status, 2);
      }
      assert.equal(parity[0].verdict, parity[1].verdict, fixture.label + ' verdict');
      assert.equal(parity[0].changed_files_count, parity[1].changed_files_count, fixture.label + ' changed scope');
      assert.equal(parity[0].dead_code_introduced, parity[1].dead_code_introduced, fixture.label + ' dead-code attribution');
      assert.equal(parity[0].duplication_introduced, parity[1].duplication_introduced, fixture.label + ' duplication attribution');
      if (fixture.label === 'warn') {
        assert.equal(parity[0].version, '4.0.1');
        assert.equal(parity[0].complexity_worsened, 3);
        assert.equal(parity[1].version, '3.59.1');
        assert.equal(parity[1].complexity_worsened, 1);
      } else {
        assert.equal(parity[0].complexity_worsened, parity[1].complexity_worsened, fixture.label + ' complexity attribution');
      }
    }
    const invalid = audit(fallows[0], 'not-a-valid-ref');
    assert.equal(invalid.status, 2);
    const malformed = join(artifacts, 'malformed.json');
    const invalidArtifact = join(artifacts, 'invalid-artifact.json');
    writeFileSync(malformed, '{broken');
    assert.equal(runReporter(malformed, 0, baseRef, git('rev-parse', 'HEAD'), invalidArtifact).status, 2);
    assert.equal(runReporter(malformed, invalid.status, baseRef, git('rev-parse', 'HEAD'), invalidArtifact).status, 2);
    assert.equal(existsSync(invalidArtifact), false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
    rmSync(artifacts, { recursive: true, force: true });
  }
});
