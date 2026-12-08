import importlib.util
import json
import os
import sys
import unittest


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

    class Reporter:
        def __init__(self):
            self.files = {}
            self.executed_nodes = set()
            self.failed_nodes = set()
            self.skipped_nodes = set()
            self.executed_files = set()
            self.extra_failures = 0

        def pytest_collection_modifyitems(self, items):
            self.files = {item.nodeid: identity_path(item.path) for item in items}
            result["case_ids"] = [
                "::".join([os.path.relpath(self.files[item.nodeid], project_root).replace(os.sep, "/"),
                            *item.nodeid.split("::")[1:]])
                for item in items
            ]

        def pytest_runtest_logreport(self, report):
            nodeid = report.nodeid
            if nodeid not in self.files:
                if report.failed:
                    self.extra_failures += 1
                return
            is_skipped = report.skipped or hasattr(report, "wasxfail")
            if report.when == "setup":
                if report.failed:
                    self.executed_nodes.add(nodeid)
                    self.failed_nodes.add(nodeid)
                    self.executed_files.add(self.files[nodeid])
                elif is_skipped:
                    self.skipped_nodes.add(nodeid)
            elif report.when == "call":
                if is_skipped:
                    self.executed_nodes.discard(nodeid)
                    self.skipped_nodes.add(nodeid)
                else:
                    self.executed_nodes.add(nodeid)
                    self.executed_files.add(self.files[nodeid])
                    if report.failed:
                        self.failed_nodes.add(nodeid)
            elif report.when == "teardown":
                if report.failed:
                    self.failed_nodes.add(nodeid)
                    self.executed_files.add(self.files[nodeid])
                    if nodeid not in self.executed_nodes and nodeid not in self.skipped_nodes:
                        self.executed_nodes.add(nodeid)

    reporter = Reporter()
    status = int(pytest.main(["-q", *targets], plugins=[reporter]))
    result["executed"] = len(reporter.executed_nodes)
    result["failed"] = len(reporter.failed_nodes) + reporter.extra_failures
    result["skipped"] = len(reporter.skipped_nodes)
    result["files"] = sorted(reporter.executed_files)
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
