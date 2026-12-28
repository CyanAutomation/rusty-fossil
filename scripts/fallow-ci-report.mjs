import { execFileSync } from 'node:child_process';
import console from 'node:console';
import { randomUUID } from 'node:crypto';
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

const count = value => Number.isSafeInteger(value) && value >= 0;
const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const sha = /^[0-9a-f]{40}$/;
const v3Version = '3.59.1';
const v4Version = '4.0.1';

function matchesHead(value, head) {
  return typeof value === 'string' && /^[0-9a-f]{7,40}$/.test(value) && head.startsWith(value);
}

function isCommonAudit(report, base, head) {
  return record(report) && [
    report.kind === 'audit',
    report.command === 'audit',
    ['pass', 'warn', 'fail'].includes(report.verdict),
    count(report.changed_files_count),
    report.base_ref === base,
    matchesHead(report.head_sha, head),
    record(report.attribution) && report.attribution.gate === 'new-only',
    report.base_snapshot_skipped !== true,
  ].every(Boolean);
}

const v3AttributionCounts = ['dead_code_introduced', 'dead_code_inherited',
  'complexity_introduced', 'complexity_inherited', 'duplication_introduced', 'duplication_inherited'];
const v4AttributionCounts = [...v3AttributionCounts,
  'invalid_suppression_marker_introduced', 'invalid_suppression_marker_inherited',
  'invalid_threshold_override_introduced', 'invalid_threshold_override_inherited',
  'styling_introduced', 'styling_inherited', 'duplication_demoted', 'diff_risk_introduced'];

function hasValidAttribution(attribution, version) {
  if (!record(attribution)) return false;
  const required = version === v4Version ? v4AttributionCounts : v3AttributionCounts;
  return required.every(key => count(attribution[key]))
    && (attribution.complexity_worsened === undefined || count(attribution.complexity_worsened))
    && (attribution.worsened === undefined || ['warn', 'error', 'off'].includes(attribution.worsened));
}

function hasCountFields(summary) {
  return record(summary)
    && ['dead_code_findings', 'complexity_findings', 'duplication_clone_groups',
      'invalid_suppression_marker_findings', 'invalid_threshold_override_findings', 'total_findings']
      .every(key => count(summary[key]))
    && typeof summary.dead_code_has_errors === 'boolean'
    && record(summary.by_rule)
    && Object.values(summary.by_rule).every(count)
    && Object.values(summary.by_rule).reduce((total, value) => total + value, 0) === summary.total_findings;
}

function isV4Section(section) {
  return record(section) && section.schema_version === 1;
}

function hasV4DeadCodeSection(section) {
  return isV4Section(section) && count(section.total_findings)
    && record(section.summary) && count(section.summary.total_findings)
    && Array.isArray(section.findings) && section.total_findings === section.summary.total_findings
    && section.findings.length === section.total_findings;
}

function hasV4DuplicationSection(section) {
  return isV4Section(section) && record(section.summary) && count(section.summary.total_findings)
    && Array.isArray(section.findings) && record(section.stats) && count(section.stats.clone_groups);
}

function hasV4HealthSection(section) {
  return isV4Section(section) && record(section.summary)
    && count(section.summary.total_findings) && Array.isArray(section.findings);
}

function hasV4ArchitectureSection(section) {
  return isV4Section(section) && record(section.summary) && count(section.total_findings)
    && count(section.summary.total_findings) && Array.isArray(section.findings)
    && section.total_findings === section.summary.total_findings
    && section.findings.length === section.total_findings;
}

const v4SectionChecks = {
  dead_code: hasV4DeadCodeSection,
  duplication: hasV4DuplicationSection,
  health: hasV4HealthSection,
  architecture: hasV4ArchitectureSection,
};

function hasV4Section(section, kind) {
  return v4SectionChecks[kind]?.(section) === true;
}

function hasV4ZeroDelta(report) {
  const noSections = ['dead_code', 'duplication', 'health', 'architecture']
    .every(key => !Object.hasOwn(report, key));
  const zeroAttribution = Object.values(report.attribution)
    .every(value => typeof value !== 'number' || value === 0);
  return report.verdict === 'pass' && report.summary.total_findings === 0 && noSections && zeroAttribution;
}

function hasNoV4SkippedAnalyses(report) {
  return report.skipped === undefined
    || (Array.isArray(report.skipped) && report.skipped.length === 0);
}

function hasV4RequiredAnalyses(report) {
  return ['dead_code', 'duplication', 'health'].every(key => hasV4Section(report[key], key));
}

function hasV4CountsMatch(report) {
  const { summary } = report;
  return hasV4RequiredAnalyses(report)
    && report.dead_code.total_findings === summary.dead_code_findings
    && report.duplication.stats.clone_groups === summary.duplication_clone_groups
    && report.health.summary.total_findings >= summary.complexity_findings;
}

function hasV4ChangedScope(report) {
  const { summary } = report;
  const skipped = summary.dead_code_skipped === true || summary.complexity_skipped === true
    || summary.duplication_skipped === true;
  const architectureValid = report.architecture === undefined
    || hasV4Section(report.architecture, 'architecture');
  return hasNoV4SkippedAnalyses(report) && !skipped
    && hasV4CountsMatch(report) && architectureValid;
}

function hasV4Counts(report) {
  const validEnvelope = report.protocol_version === 1 && report.schema_version === 1
    && report.version === v4Version && count(report.exit_code) && report.exit_code <= 1
    && hasCountFields(report.summary) && hasValidAttribution(report.attribution, v4Version);
  if (!validEnvelope) return false;
  return report.changed_files_count === 0 ? hasV4ZeroDelta(report) : hasV4ChangedScope(report);
}

function isAudit(report, base, head) {
  if (!isCommonAudit(report, base, head)) return false;
  if (report.version === v4Version) return hasV4Counts(report);
  return report.version === v3Version && report.schema_version === 15
    && hasValidAttribution(report.attribution, v3Version);
}

function isGateOutcome(outcome) {
  return record(outcome) && ['pass', 'warn', 'fail', 'skipped'].includes(outcome.status)
    && typeof outcome.enforced === 'boolean';
}

function hasConsistentGates(report, status) {
  const gates = report.gate_outcomes;
  if (!record(gates) || !Object.values(gates).every(isGateOutcome)) return false;
  const verdictGate = gates['audit-verdict'];
  const additionalFailure = Object.entries(gates).some(([key, outcome]) =>
    key !== 'audit-verdict' && ['fail', 'skipped'].includes(outcome.status) && outcome.enforced);
  return [
    status === (report.verdict === 'fail' ? 1 : 0),
    report.version !== v4Version || report.exit_code === status,
    verdictGate?.status === report.verdict,
    verdictGate?.enforced === true,
    !additionalFailure,
  ].every(Boolean);
}

export function classifyAudit(report, status, base, head) {
  const error = reason => ({ label: 'Audit execution error', reason, exit: 2 });
  if (status !== 0 && status !== 1) return error('Fallow exited with status ' + (Number.isSafeInteger(status) ? status : 'unknown') + '.');
  if (!sha.test(base) || !sha.test(head)) return error('Invalid comparison SHA.');
  if (!isAudit(report, base, head)) return error('Invalid or incomplete changed-code audit JSON.');
  if (hasDegradedAnalysis(report)) return error('Fallow reported degraded analysis; the audit is unverified.');
  if (!hasConsistentGates(report, status)) return error('Fallow exit status or analysis gates disagree with the audit verdict.');
  return {
    label: { pass: 'Clean', warn: 'Warnings', fail: 'Introduced findings' }[report.verdict],
    reason: { pass: 'No counted findings in the audited scope.', warn: 'Advisory warnings require review.', fail: 'Introduced findings require review (advisory, not a merge gate).' }[report.verdict],
    exit: 0,
    report,
  };
}

function hasDegradedAnalysis(report) {
  const pending = [report];
  const seen = new Set();
  while (pending.length) {
    const value = pending.pop();
    if (!record(value) && !Array.isArray(value)) continue;
    if (seen.has(value)) continue;
    seen.add(value);
    if (record(value) && value.degrades_analysis === true) return true;
    for (const child of Array.isArray(value) ? value : Object.values(value)) pending.push(child);
  }
  return false;
}

const attributionCounts = [
  'dead_code_introduced', 'dead_code_inherited',
  'complexity_introduced', 'complexity_inherited', 'complexity_worsened',
  'duplication_introduced', 'duplication_inherited', 'duplication_demoted',
  'styling_introduced', 'styling_inherited', 'diff_risk_introduced',
  'invalid_suppression_marker_introduced', 'invalid_suppression_marker_inherited',
  'invalid_threshold_override_introduced', 'invalid_threshold_override_inherited',
];

export function summarize(result) {
  const lines = ['## Fallow: ' + result.label, '', result.reason];
  if (result.report) {
    const { attribution, changed_files_count } = result.report;
    lines.push('', 'Changed files: ' + changed_files_count, '',
      '| Analysis | Introduced | Inherited |', '| --- | ---: | ---: |');
    for (const [key, label] of [['dead_code', 'Dead code'], ['complexity', 'Complexity'], ['duplication', 'Duplication'], ['styling', 'Styling']]) {
      const measured = suffix => count(attribution[key + '_' + suffix]) ? attribution[key + '_' + suffix] : 'Not reported';
      lines.push('| ' + label + ' | ' + measured('introduced') + ' | ' + measured('inherited') + ' |');
    }
    if (count(attribution.complexity_worsened)) lines.push('', 'Worsened complexity: ' + attribution.complexity_worsened);
    if (count(attribution.diff_risk_introduced)) lines.push('', 'Introduced diff risks: ' + attribution.diff_risk_introduced);
    lines.push('', 'See the audit log and retained raw Fallow report for complete findings and attribution; inherited debt is not a merge gate.');
  }
  return lines.join('\n') + '\n';
}

function hasUniqueHead(prefix, expected) {
  try {
    // Fallow 3.x and 4.x may emit an abbreviated SHA. Require it to identify
    // exactly the checked-out commit, not merely share a textual prefix.
    const matches = execFileSync('git', ['rev-parse', '--disambiguate=' + prefix],
      { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
    return matches === expected;
  } catch {
    return false;
  }
}

function logSummary(summary) {
  console.log(summary);
  if (!process.env.GITHUB_STEP_SUMMARY) return;
  try {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary);
  } catch {
    console.log('::warning::Could not write Fallow job summary; verdict preserved in the audit log.');
  }
}

function logProtected(value) {
  // Disable workflow commands for PR-controlled paths/messages in raw output.
  const token = randomUUID();
  console.log('::stop-commands::' + token);
  try {
    console.log(value);
  } finally {
    console.log('::' + token + '::');
  }
}

function validatedResult(file, status, base, head) {
  let report;
  try { report = JSON.parse(readFileSync(file, 'utf8')); } catch { /* classify incomplete output */ }
  const result = classifyAudit(report, /^\d+$/.test(status ?? '') ? Number(status) : 2, base, head);
  if (result.report && !hasUniqueHead(result.report.head_sha, head)) {
    return { label: 'Audit execution error', reason: 'Reported head SHA does not uniquely resolve to the expected commit.', exit: 2 };
  }
  return result;
}

function retainArtifact(result, reportFile, artifact) {
  if (!result.report || !artifact) return result;
  try {
    // Retain the exact validated Fallow JSON. An existing path is not
    // overwritten, since it might contain stale or untrusted content.
    writeFileSync(artifact, readFileSync(reportFile), {
      mode: 0o600, flag: 'wx',
    });
    return result;
  } catch {
    return { label: 'Audit execution error', reason: 'Cannot retain validated audit report.', exit: 2 };
  }
}

function logDiagnostics(file) {
  if (!file) return true;
  try {
    const diagnostics = readFileSync(file, 'utf8');
    if (diagnostics) logProtected(diagnostics);
    return true;
  } catch {
    return false;
  }
}

function main() {
  const [file, status, base, head, artifact, diagnostics] = process.argv.slice(2);
  const result = logDiagnostics(diagnostics)
    ? retainArtifact(validatedResult(file, status, base, head), file, artifact)
    : { label: 'Audit execution error', reason: 'Cannot read audit diagnostics.', exit: 2 };
  logSummary(summarize(result));
  if (result.report) logProtected(JSON.stringify(result.report, null, 2));
  if (result.exit) console.log('::error::' + result.reason);
  else if (result.label !== 'Clean') console.log('::warning::Fallow ' + result.label + '. Review the audit report.');
  process.exitCode = result.exit;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
