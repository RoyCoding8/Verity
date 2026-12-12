import importlib.util
import json
import os
import sys
import unittest
from dataclasses import dataclass, field


def identity_path(path):
    path = os.path.realpath(path)
    if os.name == "nt" and not path.startswith("\\\\?\\"):
        path = "\\\\?\\UNC\\" + path[2:] if path.startswith("\\\\") else "\\\\?\\" + path
    return path


adapter, *targets = sys.argv[1:]
result = {"executed": 0, "failed": 0, "skipped": 0, "files": [], "case_ids": []}
if adapter == "pytest":
    import pytest
    project_root = identity_path(os.getcwd())
    sys.path.insert(0, os.getcwd())

    @dataclass
    class Case:
        file: str
        reports: set = field(default_factory=set)

        def counts(self):
            setup_failed = ("setup", "failed") in self.reports
            call_ran = bool(self.reports & {("call", "passed"), ("call", "failed")})
            teardown_failed = ("teardown", "failed") in self.reports
            skipped = any(outcome == "skipped" for _, outcome in self.reports)
            executed = setup_failed or call_ran or (teardown_failed and not skipped)
            failed = setup_failed or ("call", "failed") in self.reports or teardown_failed
            return executed, failed, skipped

    class Reporter:
        def __init__(self):
            self.cases = {}
            self.extra_failures = 0

        def pytest_collection_modifyitems(self, items):
            self.cases = {item.nodeid: Case(identity_path(item.path)) for item in items}
            result["case_ids"] = [
                "::".join([os.path.relpath(self.cases[item.nodeid].file, project_root).replace(os.sep, "/"),
                            *item.nodeid.split("::")[1:]])
                for item in items
            ]

        def pytest_runtest_logreport(self, report):
            case = self.cases.get(report.nodeid)
            if case is None:
                self.extra_failures += report.failed
                return
            outcome = "skipped" if not report.failed and hasattr(report, "wasxfail") else report.outcome
            case.reports.add((report.when, outcome))

    reporter = Reporter()
    status = int(pytest.main(["-q", *targets], plugins=[reporter]))
    result["failed"] = reporter.extra_failures
    for case in reporter.cases.values():
        executed, failed, skipped = case.counts()
        result["executed"] += executed
        result["failed"] += failed
        result["skipped"] += skipped
        if executed or failed:
            result["files"].append(case.file)
else:
    sys.path.insert(0, os.getcwd())
    suite = unittest.TestSuite()
    for target in map(os.path.realpath, targets):
        relative = os.path.relpath(identity_path(target), identity_path(os.getcwd())).replace(os.sep, "/")
        spec = importlib.util.spec_from_file_location("verity_test_" + relative.encode("utf-8").hex(), target)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        tests = unittest.defaultTestLoader.loadTestsFromModule(module)
        if tests.countTestCases():
            result["files"].append(identity_path(target))
        suite.addTests(tests)
    class Reporter(unittest.TextTestResult):
        def startTest(self, test):
            result["case_ids"].append(test.id())
            super().startTest(test)

    observed = unittest.TextTestRunner(verbosity=2, resultclass=Reporter).run(suite)
    skipped = len(observed.skipped) + len(observed.expectedFailures)
    result.update(executed=max(0, observed.testsRun - skipped), failed=len(observed.errors) + len(observed.failures) + len(observed.unexpectedSuccesses), skipped=skipped)
    status = 0 if observed.wasSuccessful() else 1
result["files"] = sorted(set(result["files"]))
print("\nVERITY_RESULT=" + json.dumps(result), flush=True)
sys.exit(status or int(not result["executed"] or bool(result["skipped"]) or any(identity_path(t) not in result["files"] for t in targets)))
