"""Differential checks for the experimental compiler. Production stays on reason."""
import json
from pathlib import Path
import subprocess

import pytest

from frontend.compiler_frontend import CompilerFrontend, FrontendRequest
from frontend.computation_ir.lowering import lower_program
from frontend.computation_ir.optimizer import optimize_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.computation_ir.validation import validate_program
from frontend.language_surface.lexer import KEYWORDS, tokenize
from frontend.language_surface.parser import parse

ROOT = Path(__file__).resolve().parents[1]


def invoke(compiler, command, source, *, success=True):
    p = subprocess.run([compiler, command], input=source, text=True,
                       capture_output=True, timeout=10)
    assert p.returncode == (0 if success else 1), (p.stdout, p.stderr)
    assert not p.stderr
    return json.loads(p.stdout)


def program(expression):
    return f"module Sample {{\n  calculation Answer {{\n    result = {expression}\n  }}\n}}\n"


def test_surface_tokens(compiler):
    cases = [" ".join(sorted(KEYWORDS)), 'α 1a 21\t// comment\r\n"😀" next',
             r'''a::b -> x => y >= z <= q == m != n && t || 'a\'b' ''', ""]
    cases.extend(p.read_text() for p in sorted((ROOT / "examples/v0_5").glob("*.rsn")))
    for source in cases:
        try:
            expected = tokenize(source)
        except ValueError as exc:
            assert invoke(compiler, "tokens", source, success=False)["message"] == str(exc)
            continue
        actual = invoke(compiler, "tokens", source)
        assert [(t["token_type"], t["value"], t["line"], t["column"]) for t in actual] == [
            (t.token_type.value, t.value, t.line, t.column) for t in expected]
        for t in actual:
            assert source.encode()[t["start"]:t["end"]].decode() == t["value"]
            prefix = source.encode()[:t["start"]].decode().split("\n")[-1]
            assert t["utf16_column"] == len(prefix.encode("utf-16-le")) // 2


@pytest.mark.parametrize("expression", ["missing", "1 +", "2 + true", "1 && 2",
                                        "3 == true", "@", '"oops'])
def test_diagnostics(compiler, expression):
    source = program(expression)
    expected, = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics
    actual = invoke(compiler, "compile", source, success=False)
    assert (actual["code"], actual["message"], actual["severity"]) == (
        expected.code, expected.message, "ERROR")
    if expected.location.line is not None:
        assert (actual["line"], actual["column"]) == (expected.location.line, expected.location.column)


@pytest.mark.parametrize("source", [
    *(p.read_text() for p in sorted((ROOT / "examples/v0_5").glob("00[123]_*.rsn"))),
    *(program(expr) for expr in ["2 + 3 * 4", "(2 + 3) * 4", "10 - 4 - 2", "-5 % 3",
                                 "3 > 2 && !false", "1 == 2 || 4 <= 5", "false",
                                 "9223372036854775807 + 1", "2 % 0"]),
])
def test_ir_and_runtime(compiler, native_runtime_host, source):
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    raw = lower_program(parse(source))
    assert invoke(compiler, "lower", source) == raw
    actual = invoke(compiler, "compile", source)
    expected = optimize_program(raw)
    assert actual == expected
    assert not validate_program(actual)
    def execute(doc):
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        return result.ok, result.calculation_results, result.error_code
    assert execute(actual) == execute(expected)


def test_unsupported_and_depth_limit(compiler):
    for source in [program("f(42)"), program("1") + "module Other {\n",
                   program("(" * 10000 + "1" + ")" * 10000), program("+".join(["1"] * 10000))]:
        assert invoke(compiler, "compile", source, success=False)["severity"] == "ERROR"


@pytest.mark.parametrize("body", [
    "let a = 6\n    let b = a + 1\n    result = a * b",
    "let x = 2\n    let y = x + 4\n    let z = x + 4\n    result = y + z",
    "let unused = 1\n    result = 42",
    "result = Base + Base\n  }\n  calculation Base {\n    result = 21",
])
def test_bindings_and_forward_references(compiler, body):
    source = program("42").replace("result = 42", body)
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    raw = lower_program(parse(source))
    assert invoke(compiler, "lower", source) == raw
    assert invoke(compiler, "compile", source) == optimize_program(raw)


@pytest.mark.parametrize("source", [
    (ROOT / "examples/v0_5/invalid/calculation_cycle.rsn").read_text(),
    (ROOT / "examples/v0_8/reasoning_runtime/invalid_parse.rsn").read_text(),
    program("42").replace("result = 42", "let x = 1\n    let x = 2\n    result = x"),
    program("1")[:-2] + "  calculation Answer {\n    result = 2\n  }\n}\n",
])
def test_declaration_diagnostics(compiler, source):
    expected, = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics
    actual = invoke(compiler, "compile", source, success=False)
    assert (actual["code"], actual["message"]) == (expected.code, expected.message)


FUNCTIONS = """module Demo {
  pub fn Evaluate(x: int, y: int) -> bool {
    let total = Add(y, x)
    return Positive(total)
  }
  fn Positive(n: int) -> bool { return n > 0 }
  fn Add(x: int, y: int) -> int { return x + y }
  calculation Answer -> bool {
    result = Evaluate(Add(Base, 1), -2)
  }
  calculation Base {
    result = 21
  }
}
"""


@pytest.mark.parametrize("source", [
    next((ROOT / "examples/v0_5").glob("004_*.rsn")).read_text(),
    FUNCTIONS,
    """module Demo {
  calculation Answer {
    result = Demo::Half(5.0)
  }
  export fn Half(x: Float): Float { return x / 2 }
}
""",
    """module Demo {
  pub fn Label(x: string) -> string { return x }
  calculation Answer {
    result = Label("予測")
  }
}
""",
    """module Demo {
  pub fn Enabled(flag: bool) -> bool { return !flag }
  pub fn Always() -> bool { return Enabled(false) }
}
""",
    """module Demo {
  fn A(x: int) -> int { return B(x) }
  fn B(x: int) -> int { return A(x) }
}
""",
])
def test_function_ir(compiler, source):
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    raw = lower_program(parse(source))
    for mode, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        actual = invoke(compiler, mode, source)
        assert actual == expected
        assert not validate_program(actual)


@pytest.mark.parametrize("mode", ["lower", "compile"])
def test_function_runtime(compiler, native_runtime_host, mode):
    actual = invoke(compiler, mode, FUNCTIONS)
    expected = lower_program(parse(FUNCTIONS))
    if mode == "compile":
        expected = optimize_program(expected)
    for inputs, answer in [({"x": -2, "y": 3}, True), ({"x": 1, "y": -2}, False),
                           ({"x": True, "y": 2}, None), ({"x": 2}, None)]:
        def execute(doc):
            result = run_ir(doc, binary=native_runtime_host, entry="Demo::Evaluate",
                            inputs=inputs, filesystem_read=False, filesystem_write=False)
            return result.ok, result.calculation_results, result.error_code
        observed = execute(actual)
        assert observed == execute(expected)
        assert observed[0] == (answer is not None)
        if observed[0]:
            assert list(observed[1].values()) == [answer]


@pytest.mark.parametrize("fn, call", [
    ("F(x: int) -> int { return true }", "F(1)"),
    ("F(x: int) -> int { return x }", "F(false)"),
    ("F(x: int) -> int { return x }", "F()"),
    ("F(x: int) -> int { return x }", "F(1, 2)"),
    ("F(x: int, x: int) -> int { return x }", "F(1, 2)"),
    ("F(x: int) -> int { return missing }", "F(1)"),
    ("F(x: int) -> int { }", "F(1)"),
    ("F(x: int) -> int {\n let x = 1\n return x\n }", "F(1)"),
    ("F(x: int) -> int { return x }", "F(1,)"),
])
def test_function_diagnostics(compiler, fn, call):
    source = program(call).replace("  calculation", f"  fn {fn}\n  calculation")
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    for mode in ["lower", "compile"]:
        actual = invoke(compiler, mode, source, success=False)
        assert (actual["code"], actual["message"]) == (expected.code, expected.message)


@pytest.mark.parametrize("fn", [
    "fn F(x: int) -> int { return x }\n  fn F(y: int) -> int { return y }",
    "fn F(x: int) -> int {\n    return x\n    return x\n  }",
    "fn F(x: int) -> bool { return true }",
    "fn F(x: int,) -> int { return x }",
])
def test_signature_diagnostics(compiler, fn):
    source = f"module Demo {{\n  {fn}\n  calculation Answer -> int {{\n    result = F(1)\n  }}\n}}"
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    actual = invoke(compiler, "compile", source, success=False)
    assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def test_inline_substitution_and_numeric_comparison(compiler, native_runtime_host):
    source = """module Demo {
  pub fn Swap(
    x: int,
    y: int
  ) -> bool {
    return Difference(y, x) > 1.5
  }
  fn Difference(x: int, y: int) -> int {
    let delta = x - y
    return delta
  }
  calculation Answer {
    result = Swap(3, 5)
  }
}
"""
    raw = lower_program(parse(source))
    for command, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        actual = invoke(compiler, command, source)
        assert actual == expected
        result = run_ir(actual, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results == {"Answer": True}


@pytest.mark.parametrize("call", ["Sample::F(false)", "Sample::F(1, 2)", "F(false)"])
def test_check_arguments_even_if_unused_or_qualified(compiler, call):
    source = program(call).replace("  calculation", "  fn F(x: int) -> int { return 42 }\n  calculation")
    assert invoke(compiler, "compile", source, success=False)["code"] == "TYP-0002"


def control_source(body, argument=5):
    return ("module Flow {\n  fn Eval(n: int) -> int {\n" + body + "\n  }\n"
            "  calculation Answer {\n    result = Eval(" + str(argument) + ")\n  }\n}\n")


@pytest.mark.parametrize("source,answer", [
    (next((ROOT / "examples/v0_5").glob("005_*.rsn")).read_text(), 42),
    *((control_source("""    if n < 0 {
      return -n
    } elif n == 0 {
      return 42
    } else {
      return n * 2
    }""", n), result) for n, result in [(-3, 3), (0, 42), (4, 8)]),
    (control_source("""    let i: int = 0
    while i < n {
      let positive = n > 0
      if positive {
        i = i + 1
      }
    }
    return i"""), 5),
    (control_source("""    let i = 0
    while i < n {
      i = i + 1
      if i == 3 {
        return i
      }
    }
    return 0"""), 3),
    (control_source("""    let i = 0
    let value = 0
    while i < n {
      let double = i + i
      i = i + 1
      value = double + (i + i)
    }
    return value"""), 18),
    (control_source("""    let i = 0
    let total = 0
    while i < n {
      i = i + 1
      if i == 2 {
        continue
      }
      if i > 4 {
        break
      }
      total = total + i
    }
    return total"""), 8),
    (control_source("""    let i = 0
    loop {
      i = i + 1
      if i >= n {
        break
      }
      continue
    }
    return i"""), 5),
    (control_source("""    let total = 0
    let values = [1, 2, 3, n]
    for item in values {
      if item == 2 {
        continue
      }
      total = total + item
    }
    return total"""), 9),
    (control_source("""    for item in [2, 4, 7] {
      if item > n {
        return item
      }
    }
    return 0"""), 7),
    (control_source("""    let count = 0
    for i in [1, 2] {
      let j = 0
      loop {
        j = j + 1
        if j > i {
          break
        }
        count = count + 1
      }
    }
    return count"""), 3),
    (control_source("""    while false {
      return 1 % 0
    }
    if 2 > 1 {
      return n
    }
    return 0"""), 5),
    ("""module Flow {
  calculation Base {
    result = 4
  }
  calculation Answer {
    let x = 0
    while x < Base {
      x = x + 1
    }
    if x == 4 {
      result = x * 2
    } else {
      result = 0
    }
  }
}
""", 8),
    (control_source("""    if n <= 1 {
      return 1
    }
    return n * Eval(n - 1)"""), 120),
])
def test_control_flow(compiler, native_runtime_host, source, answer):
    reference = CompilerFrontend.analyze(FrontendRequest(source))
    assert reference.ok, reference.diagnostics
    raw = lower_program(parse(source))
    for command, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        actual = invoke(compiler, command, source)
        assert actual == expected
        diagnostics = validate_program(actual)
        if command == "lower" and diagnostics:
            # The reference leaves an unreachable merge when every arm exits.
            assert diagnostics == validate_program(expected)
            assert all("if_merge_" in d and "unreachable" in d for d in diagnostics)
            continue
        assert not diagnostics
        result = run_ir(actual, binary=native_runtime_host, filesystem_read=False,
                        filesystem_write=False, limits={"max_loop_iterations": 100})
        assert result.ok and result.calculation_results["Answer"] == answer


@pytest.mark.parametrize("body", [
    "if n {\nreturn 1\n}\nreturn 2",
    "while n {\nbreak\n}\nreturn 2",
    "if n > 1 {\nreturn 1\n}",
    "if n > 1 {\nreturn true\n}\nreturn 0",
    "if true {\nreturn 1\n} else {\nreturn 2\n}\nreturn 3",
    "if true {\nlet inner = 1\n}\nreturn inner",
    "break\nreturn 1", "continue\nreturn 1",
    "while true {\nbreak\nreturn missing\n}\nreturn 0",
    "for x in [1, 2] {\nx = 1\n}\nreturn 0",
    "let i: int = false\nreturn i",
    "n = 2\nreturn n", "missing = 1\nreturn n",
    "let i = 1\ni = false\nreturn i",
    "for x in n {\nbreak\n}\nreturn 0",
    "for n in [1, 2] {\nbreak\n}\nreturn 0",
])
def test_control_diagnostics(compiler, body):
    source = control_source(body)
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    for mode in ["lower", "compile"]:
        actual = invoke(compiler, mode, source, success=False)
        assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def test_loop_limit(compiler, native_runtime_host):
    source = control_source("loop {\ncontinue\n}\nreturn 1")
    for mode in ["lower", "compile"]:
        actual = invoke(compiler, mode, source)
        expected = lower_program(parse(source))
        if mode == "compile":
            expected = optimize_program(expected)
        def execute(doc):
            result = run_ir(doc, binary=native_runtime_host, limits={"max_loop_iterations": 4},
                            filesystem_read=False, filesystem_write=False)
            assert not result.ok
            return result.error_code, result.error_message
        assert execute(actual) == execute(expected)


def test_array_loop_entry(compiler, native_runtime_host):
    source = """module Flow {
  pub fn Sum(xs: [int]) -> int {
    let total = 0
    for x in xs {
      total = total + x
    }
    return total
  }
}
"""
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke(compiler, mode, source)
        assert doc == reference
        assert not validate_program(doc)
        for values in [[], [4], [-1, 0, 2]]:
            result = run_ir(doc, binary=native_runtime_host, entry="Flow::Sum",
                            inputs={"xs": values}, filesystem_read=False, filesystem_write=False)
            assert result.ok and list(result.calculation_results.values()) == [sum(values)]


@pytest.mark.parametrize("body", [
    "if 1 {\nresult = 1\n} else {\nresult = 2\n}",
    "if true {\nresult = 1\n}",
    "if true {\nresult = 1\n}\nresult = 2",
    "result = 1\nresult = 2",
    "while false {\nlet inner = 1\n}\nresult = inner",
    "loop {\nbreak\n}\ncontinue\nresult = 0",
])
def test_calculation_control_diagnostics(compiler, body):
    source = program("1").replace("result = 1", body)
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    actual = invoke(compiler, "compile", source, success=False)
    assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def test_forward_calculation_in_branch_preserves_runtime_error(compiler, native_runtime_host):
    source = """module Flow {
  calculation Answer {
    if Base > 0 {
      result = 1
    } else {
      result = 0
    }
  }
  calculation Base {
    result = 4
  }
}
"""
    expected = optimize_program(lower_program(parse(source)))
    actual = invoke(compiler, "compile", source)
    assert actual == expected
    for doc in [expected, actual]:
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert not result.ok and result.error_code == "RT-NAME-001"


def test_reassigned_local_does_not_supply_an_old_constant(compiler, native_runtime_host):
    source = """module Flow {
  calculation Answer {
    let i = 0
    i = 1
    let sum = 0
    while i < 4 {
      sum = sum + i
      i = i + 1
    }
    result = sum
  }
}
"""
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        native = invoke(compiler, mode, source)
        for doc in [reference, native]:
            result = run_ir(doc, binary=native_runtime_host, trace_enabled=True,
                            trace_config={"mode": "full"}, filesystem_read=False,
                            filesystem_write=False)
            assert result.ok and result.calculation_results == {"Answer": 6}
            assert [step["iteration"] for step in result.metadata["loop_trace"]] == [1, 2, 3]
        assert native == reference


def collection_source(body, declarations=""):
    return f"module Demo {{\n{declarations}\n  calculation Answer {{\n{body}\n  }}\n}}\n"


POINT = """  struct Point {
    x: int
    y: int
  }"""


@pytest.mark.parametrize("source,answer", [
    (collection_source("""    let xs: [int] = []
    let a = array.append(xs, 2)
    let b = array.prepend(a, 1)
    let c = array.concat(b, [3, 4])
    c[2] = 9
    result = c[0] + c[2] + c.length"""), 14),
    (collection_source("""    let xs = [[1, 2], [3, 4]]
    xs[1][0] = 7
    result = xs[1][0]"""), 7),
    (collection_source("""    let p = Point { x: 1, y: 2 }
    p.x = p.y + 3
    result = p.x""", POINT), 5),
    (collection_source("""    let p = Point {
      x: 2
      y: 3
    }
    let points: [Point] = [p]
    result = Total(points)""", POINT + """
  pub fn Total(points: [Point]) -> int {
    let sum = 0
    for p in points {
      sum = sum + p.x + p.y
    }
    return sum
  }"""), 5),
    (collection_source("""    let p = Point { x: 2, y: 3 }
    result = Scale(p)""", POINT + """
  fn Scale(p: Point) -> int { return p.x * p.y }"""), 6),
])
def test_collection_ir(compiler, native_runtime_host, source, answer):
    reference = CompilerFrontend.analyze(FrontendRequest(source))
    assert reference.ok, reference.diagnostics
    raw = lower_program(parse(source))
    for mode, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        actual = invoke(compiler, mode, source)
        assert actual == expected
        assert not validate_program(actual)
        result = run_ir(actual, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results["Answer"] == answer


@pytest.mark.parametrize("body,answer", [
    ('let s = set {\nnull\n}\nresult = s.length', 1),
    ('let m = map {\n10: 3\n}\nlet alias = m\nm[10] = 4\nresult = alias[10]', 4),
    ('let s = set {\n1\n2\n}\nlet t = set {\n2\n1\n}\nresult = s != t', False),
    ('let pair = ("Ada", 91)\nresult = pair[1]', 91),
    ('let tags: set<string> = set {\n"stable"\n"native"\n}\nresult = tags', ["stable", "native"]),
    ('let scores: map<string, int> = map {\n"Ada": 91\n"Lin": 88\n}\nresult = scores["Ada"]', 91),
    ('let pair = ("score", 42)\nresult = pair.1', 42),
    ('let ids: set<int> = set {\n2\n4\n6\n}\nlet total = 0\nfor id in ids {\ntotal = total + id\n}\nresult = total', 12),
    ('let scores: map<string, int> = map {\n"a": 1\n"b": 4\n}\nlet key = "b"\nscores[key] = 7\nresult = scores[key] + scores.length', 9),
    ('let data = map {\n1: [3, 4]\n2: [5, 6]\n}\nresult = data[2][1]', 6),
])
def test_native_collection_execution(compiler, native_runtime_host, body, answer):
    source = collection_source(body)
    reference = CompilerFrontend.analyze(FrontendRequest(source))
    assert reference.ok, reference.diagnostics
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        actual = invoke(compiler, mode, source)
        assert actual == reference
        assert not validate_program(actual)
        result = run_ir(actual, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results["Answer"] == answer, result.error_message


@pytest.mark.parametrize("body", [
    "let a = [1, true]\nresult = a",
    "let a: [int] = [true]\nresult = a",
    "let a = [1,]\nresult = a",
    "let a = (1,)\nresult = a",
    "let a = [1]\nresult = array.append(a)",
    "let a = 1\nresult = array.prepend(a, 0)",
    "let a = [1]\nresult = array.concat(a, 2)",
    "let a = [1, 2]\nresult = a[false]",
    "let a = [1, 2]\na[0] = false\nresult = a",
    "let a = [1, 2]\nresult = array.append(a, false)",
    "let a = [1, 2]\nresult = array.concat(a, [false])",
    "let p = Point { x: 1 }\nresult = p",
    "let p = Point { x: true, y: 2 }\nresult = p",
    "let p = Point { x: 1, y: 2 }\nresult = p.z",
    "let p = Point { x: 1, y: 2 }\np.x = true\nresult = p",
    "let pair = (1, true)\nresult = pair < pair",
    "let pair = (1, true)\nresult = pair[-1]",
    "let pair = (1, true)\nresult = pair[0 + 1]",
    "let pair = (1, true)\nresult = pair.2",
    "let pair = (1, true)\nresult = pair[2]",
    "let pair = (1, true)\nlet i = 0\nresult = pair[i]",
    "let pair = (1, true)\npair[0] = 3\nresult = pair",
    "let ids = set {\n1\n1\n}\nresult = ids",
    "let ids = set {\n1\ntrue\n}\nresult = ids",
    'let m = map {\n"x": 1\n"x": 2\n}\nresult = m',
    'let m = map {\n"x": 1\n}\nresult = m[false]',
])
def test_collection_diagnostics(compiler, body):
    source = collection_source(body, POINT)
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    for mode in ["lower", "compile"]:
        actual = invoke(compiler, mode, source, success=False)
        assert (actual["code"], actual["message"]) == (expected.code, expected.message)


@pytest.mark.parametrize("body,answer", [
    ("let a = [1]\nlet b = [1]\na[0] = 7\nresult = b[0]", 1),
    ("let a = [1]\nlet b = a\na[0] = 7\nresult = b[0]", 7),
    ("let a = Point {x: 1, y: 2}\nlet b = Point {x: 1, y: 2}\na.x = 7\nresult = b.x", 1),
    ("let a = Point {x: 1, y: 2}\nlet b = a\na.x = 7\nresult = b.x", 7),
])
def test_mutable_literal_identity(compiler, native_runtime_host, body, answer):
    source = collection_source(body, POINT)
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke(compiler, mode, source)
        assert doc == reference
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results == {"Answer": answer}


@pytest.mark.parametrize("body,answer,error", [
    ('let m = map {\n10: 1\n}\nm[11] = 2\nresult = m', None, "RT-INDEX-002"),
    ('let m: map<int, int> = map {\n}\nresult = m.length', 0, None),
    ("let x = 1\nlet s = set {\nx\n1\n}\nresult = s.length", None, "RT-COLLECTION-001"),
    ('let x = 2\nlet m = map {\nx: 3\n2: 4\n}\nresult = m.length', None, "RT-COLLECTION-001"),
    ('let m = map {\n"x": 2\n}\nresult = m["z"]', None, "RT-INDEX-002"),
    ("let xs = [1]\nresult = xs[2]", None, "RT-INDEX-002"),
    ("let s = set {\n2\n1\n}\nlet t = set {\n1\n2\n}\nresult = s == t", True, None),
    ('let a = map {\n"x": 2\n"y": 3\n}\nlet b = map {\n"y": 3\n"x": 2\n}\nresult = a == b', True, None),
    ('let a = map {\n"x": 2\n"y": 3\n}\nlet total = 0\nfor pair in a {\ntotal = total + pair.1\n}\nresult = total', 5, None),
])
def test_native_key_semantics(compiler, native_runtime_host, body, answer, error):
    source = collection_source(body)
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke(compiler, mode, source)
        assert doc == reference
        assert not validate_program(doc)
        result = run_ir(doc, binary=native_runtime_host, limits={"max_loop_iterations": 100},
                        filesystem_read=False, filesystem_write=False)
        assert result.error_code == error
        assert result.ok == (error is None)
        if result.ok:
            assert result.calculation_results == {"Answer": answer}


@pytest.mark.parametrize("annotation,expr,argument,answer,error", [
    ("[Point]", "xs[0].y", [{"x": 1, "y": 9}], 9, None),
    ("[Point]", "xs[0].y", [{"x": 1}], None, "RTH-INPUT-001"),
    ("(int, string)", "xs.0", [7, "ok"], 7, None),
    ("(int, string)", "xs.0", [7], None, "RTH-INPUT-001"),
    ("[map<int, int>]", 'xs[0][10]', [[[10, 3]]], 3, None),
    ("[map<int, int>]", 'xs[0][10]', [[[10, 3], [10, 4]]], None, "RT-COLLECTION-001"),
    ("map<string, set<int>>", 'xs["a"].length', [["a", [7, 8]]], 2, None),
    ("map<string, set<int>>", 'xs["a"].length', [["a", [7, 7]]], None, "RT-COLLECTION-001"),
    ("map<string, (int, string)>", 'xs["b"][0]', [["b", [9, "ok"]]], 9, None),
    ("map<string, int>", 'xs["b"]', [["b", "bad"]], None, "RTH-INPUT-001"),
    ("set<int>", "xs.length", [1, 2], 2, None),
    ("set<int>", "xs.length", [1, 1], None, "RT-COLLECTION-001"),
    ("map<string, int>", 'xs["b"]', [["a", 2], ["b", 9]], 9, None),
    ("map<string, int>", 'xs["b"]', [["b", 2], ["b", 9]], None, "RT-COLLECTION-001"),
])
def test_native_collection_entry(compiler, native_runtime_host, annotation, expr, argument, answer, error):
    source = ("module Demo {\n" + POINT + "\n"
              f"  pub fn Read(xs: {annotation}) -> int {{ return {expr} }}\n}}\n")
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke(compiler, mode, source)
        assert doc == reference
        assert not validate_program(doc)
        result = run_ir(doc, binary=native_runtime_host, entry="Demo::Read", inputs={"xs": argument},
                        filesystem_read=False, filesystem_write=False)
        assert result.error_code == error
        assert result.ok == (error is None)
        if result.ok:
            assert result.calculation_results == {"fn.Demo::Read": answer}


@pytest.mark.parametrize("decl", [
    "struct P { x: int, x: bool }",
    "struct P { x: P }",
    "struct A { b: B }\nstruct B { a: A }",
    "struct P { x: Missing }",
])
def test_struct_layout_diagnostics(compiler, decl):
    source = collection_source("result = 1", decl)
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    actual = invoke(compiler, "compile", source, success=False)
    assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def match_source(ty, arms, arg="1", decl=""):
    return f"""module Demo {{
{decl}
  fn Score(value: {ty}) -> int {{
    match value {{
{arms}
    }}
  }}
  calculation Answer {{
    result = Score({arg})
  }}
}}
"""


COLOR = "  enum Color {\n    Red\n    Blue\n  }"


def test_enum_key_collections(compiler, native_runtime_host):
    source = collection_source("""
    let colors: set<Color> = set {
      Color.Red
      Color.Blue
    }
    let values: map<Color, int> = map {
      Color.Red: 7
    }
    result = colors.length + values[Color.Red]
    """, COLOR)
    raw = lower_program(parse(source))
    for mode, reference in [("lower", raw), ("compile", optimize_program(raw))]:
        assert invoke(compiler, mode, source) == reference
        assert run_ir(reference, binary=native_runtime_host).calculation_results == {"Answer": 9}


@pytest.mark.parametrize("source,answer", [
    ((ROOT / "examples/v0_5/009_optional_match.rsn").read_text(), 42),
    (match_source("optional<Color>", """some(color) => {
      match color {
        Color.Red => return 1
        Color.Blue => return 2
      }
    }
    none => return 0""", "some(Color.Blue)", COLOR), 2),
    (match_source("optional<int>", "some(x) when x > 3 => return x\nsome(y) => return -y\nnone => return 0", "some(2)"), -2),
    (match_source("optional<int>", "none | some(0) => return 0\nsome(x) => return x", "none"), 0),
    (match_source("Color", "Color.Red | Color.Blue => return 9", "Color.Blue", COLOR), 9),
    (match_source("int", "-5..0 => return 2\n1..<4 => return 3\n_ => return 4", "4"), 4),
    (match_source("float", "0.5..1.5 => return 2\ndefault => return 0", "1.25"), 2),
    (match_source("bool", "true => return 2\nfalse => return 3", "false"), 3),
    (match_source("string", '"yes" => return 8\ndefault => return 0', '"yes"'), 8),
    (match_source("Point", "Point { x: 0, y } when y > 0 => return y\nPoint { } => return 0",
                  "Point { x: 0, y: 9 }", POINT), 9),
    (collection_source("""    let subject: optional<int> = some(6)
    let threshold = 4
    match subject {
      some(x) when x > threshold => result = x
      some(y) => result = 0
      none => result = -1
    }"""), 6),
    (collection_source("""    let count = 0
    for n in [1, 2, 3, 4] {
      match n {
        1 => continue
        4 => break
        default => count = count + n
      }
    }
    result = count"""), 5),
])
def test_match_ir_and_execution(compiler, native_runtime_host, source, answer):
    analysis = CompilerFrontend.analyze(FrontendRequest(source))
    assert analysis.ok, analysis.diagnostics
    raw = lower_program(parse(source))
    for mode, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke(compiler, mode, source)
        assert doc == expected
        diagnostics = validate_program(doc)
        if diagnostics:
            assert mode == "lower" and diagnostics == validate_program(expected)
            assert all("match_merge_" in d and "unreachable" in d for d in diagnostics)
            continue
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results["Answer"] == answer, result.error_message


@pytest.mark.parametrize("source", [
    *((ROOT / "tests" / f"{name}.rsn").read_text() for name in [
        "esr_003", "esr_004", "msi_005", "msi_006", "msi_303", "msi_304", "msi_305",
        "op_005", "op_006", "pg_002", "pg_003", "rp_004", "sex_001", "sex_006",
        "spm_004", "spm_005"]),
    match_source("int", "1 | 2..4 => return 1\ndefault => return 0"),
    match_source("optional<bool>", "some(true) => return 1\nnone => return 0", "none"),
    collection_source("result = some(1) == some(false)"),
    collection_source("result = some(1) == 1"),
    collection_source("let x = none\nresult = 1"),
    collection_source("let x: optional<int> = 1\nresult = x"),
    collection_source("let x: optional<int> = some(false)\nresult = x"),
    collection_source("let x: optional<int> = some(1)\nresult = x + 2"),
    match_source("optional<int>", "some(n) when n > 0 => return n\nnone => return 0", "none"),
    match_source("int", "some(n) => return n\ndefault => return 0"),
    match_source("bool", "true => return 1", "true"),
    match_source("int", "true => return 1\ndefault => return 0"),
    match_source("Color", "Color.Green => return 1\ndefault => return 0", "Color.Red", COLOR),
])
def test_pattern_diagnostics(compiler, source):
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    for mode in ["lower", "compile"]:
        actual = invoke(compiler, mode, source, success=False)
        assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def test_optional_input(compiler, native_runtime_host):
    source = match_source("optional<int>", "some(n) => return n\nnone => return -1", "none")
    source = source.replace("fn Score", "pub fn Score")
    doc = invoke(compiler, "compile", source)
    assert doc == optimize_program(lower_program(parse(source)))
    for argument, answer in [(None, -1), (0, 0), (42, 42), (True, None)]:
        result = run_ir(doc, binary=native_runtime_host, entry="Demo::Score", inputs={"value": argument},
                        filesystem_read=False, filesystem_write=False)
        if answer is None:
            assert not result.ok and result.error_code == "RTH-INPUT-001"
        else:
            assert result.ok and list(result.calculation_results.values()) == [answer]


def test_public_enum_input_abi(compiler, native_runtime_host):
    source = match_source("Color", "Color.Red => return 1\nColor.Blue => return 2", "Color.Blue", COLOR)
    source = source.replace("fn Score", "pub fn Score")
    doc = invoke(compiler, "compile", source)
    assert doc == optimize_program(lower_program(parse(source)))
    result = run_ir(doc, binary=native_runtime_host, entry="Demo::Score", inputs={"value": "Blue"},
                    filesystem_read=False, filesystem_write=False)
    assert not result.ok and result.error_code == "RTH-INPUT-001"


@pytest.mark.parametrize("argument,answer", [("0", -1), ("3", 3)])
def test_optional_return(compiler, native_runtime_host, argument, answer):
    source = match_source("optional<int>", "some(n) => return n\nnone => return -1",
                          f"Maybe({argument})", """  fn Maybe(n: int) -> optional<int> {
    if n > 0 {
      return some(n)
    }
    return none
  }""")
    doc = invoke(compiler, "compile", source)
    assert doc == optimize_program(lower_program(parse(source)))
    assert not validate_program(doc)
    result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
    assert result.ok and result.calculation_results["Answer"] == answer


LIBRARY = """pub module Math {
  pub fn Twice(x: int) -> int { return x * 2 }
  fn Hidden() -> int { return 7 }
}
"""


def consumer(target, expr):
    return f"""model App {{
  {target}
  calculation Answer {{
    result = {expr}
  }}
}}
"""


@pytest.mark.parametrize("source", [
    LIBRARY + consumer("import Math", "Math::Twice(21)"),
    consumer("import Math as M", "M::Twice(21)") + LIBRARY,
    LIBRARY + consumer("import Math.Twice as T", "T::Twice(21)"),
    LIBRARY + consumer("", "Math::Twice(21)"),
    "package demo\n" + LIBRARY + consumer("import demo.Math", "Math::Twice(21)"),
    "package demo\n" + LIBRARY + consumer("", "demo::Math::Twice(21)"),
    LIBRARY + consumer("", "42") + "module Empty {\n}\n",
])
def test_module_ir(compiler, native_runtime_host, source):
    raw = lower_program(parse(source))
    for mode, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke(compiler, mode, source)
        assert doc == expected
        assert not validate_program(doc)
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results == {"Answer": 42}


@pytest.mark.parametrize("source", [
    LIBRARY + LIBRARY,
    LIBRARY + consumer("import Math", "Math::Hidden()"),
    LIBRARY + consumer("import Math.Hidden", "1"),
    LIBRARY + consumer("import Math", "Math::Missing()"),
    LIBRARY + consumer("import Math as Answer", "1"),
    LIBRARY + consumer("import Math\n  import Math", "1"),
    LIBRARY + consumer("import Math.Nope", "1"),
    LIBRARY + LIBRARY.replace("Math", "Other") + consumer("import Math\n  import Other", "1"),
    LIBRARY.replace("pub fn", "fn") + consumer("import Math", "1"),
    consumer("import Missing", "1"),
    consumer("import runtime", "1"),
    "package p\n" + consumer("import p.Missing", "1"),
    consumer("import App", "1"),
    "module A {\n import B\n}\nmodule B {\n import A\n}\n",
])
def test_namespace_diagnostics(compiler, source):
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    for mode in ("lower", "compile"):
        actual = invoke(compiler, mode, source, success=False)
        assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def invoke_files(compiler, mode, paths, success=True):
    p = subprocess.run([compiler, mode, *paths], text=True, capture_output=True,
                       stdin=subprocess.DEVNULL, env={"PATH": ""})
    assert p.returncode == (0 if success else 1), (p.stdout, p.stderr)
    return json.loads(p.stdout)


@pytest.mark.parametrize("reverse", [False, True])
def test_package_files(compiler, native_runtime_host, tmp_path, reverse):
    from toolchain.pipeline import compile_package_sources
    sources = [
        (consumer("import demo.Middle as m", "m::Twice(20)"), tmp_path / "app.rsn"),
        ("""module Middle {
  import demo.Math
  pub fn Twice(x: int) -> int { return Math::Twice(Inc(x)) }
  fn Inc(x: int) -> int { return x + 1 }
}
""", tmp_path / "middle.rsn"),
        ("package demo\n" + LIBRARY, tmp_path / "math.rsn"),
    ]
    if reverse:
        sources.reverse()
    for source, path in sources:
        path.write_text(source)
    raw = lower_program(compile_package_sources(sources).surface_ast)
    for mode, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke_files(compiler, mode, [path for _, path in sources])
        assert doc == expected
        assert not validate_program(doc)
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results == {"Answer": 42}


def test_conflicting_packages(compiler, tmp_path):
    paths = [tmp_path / "a.rsn", tmp_path / "b.rsn"]
    for name, path in zip(("alpha", "beta"), paths):
        path.write_text(f"package {name}\n" + LIBRARY)
    error = invoke_files(compiler, "compile", paths, success=False)
    assert error["message"] == "PV-2 package declaration conflicts across source files"


@pytest.mark.parametrize("target,expr", [
    ("import Math", "Twice(21)"),
    ("import Math.Twice as Double", "Double(21)"),
    ("import Math.Twice", "Twice(21)"),
])
def test_imported_call_uses_canonical_runtime_id(compiler, native_runtime_host, target, expr):
    source = LIBRARY + consumer(target, expr)
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    # Reference IR leaves a bare import unqualified. The VM needs the defining ID.
    for mode in ("lower", "compile"):
        doc = invoke(compiler, mode, source)
        assert not validate_program(doc)
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results == {"Answer": 42}


BASE = """module Data {
  pub calculation Base {
    result = 21
  }
}
"""


@pytest.mark.parametrize("target,expr", [
    ("import Data", "Base * 2"),
    ("import Data.Base as n", "n * 2"),
    ("import Data as d", "d::Base * 2"),
    ("", "Data::Base * 2"),
])
def test_forward_calculation_dependency(compiler, native_runtime_host, tmp_path, target, expr):
    paths = [tmp_path / "app.rsn", tmp_path / "data.rsn"]
    paths[0].write_text(consumer(target, expr))
    paths[1].write_text(BASE)
    for mode in ("lower", "compile"):
        doc = invoke_files(compiler, mode, paths)
        assert doc["calculations"] == ["Base", "Answer"]
        assert not validate_program(doc)
        result = run_ir(doc, binary=native_runtime_host, filesystem_read=False, filesystem_write=False)
        assert result.ok and result.calculation_results == {"Base": 21, "Answer": 42}


@pytest.mark.parametrize("source", [
    BASE + consumer("", "Base"),
    BASE + consumer("import Data as d", "Base"),
    "module Shapes {\n export struct Point { x: int }\n}\n" + consumer("", "Point { x: 1 }.x"),
    "module Colors {\n export enum Color {\n Red\n }\n}\n" + consumer("", "Color.Red"),
])
def test_module_visibility(compiler, source):
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    actual = invoke(compiler, "compile", source, success=False)
    assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def test_package_source_diagnostics(compiler, tmp_path):
    paths = [tmp_path / "lib.rsn", tmp_path / "app.rsn"]
    paths[0].write_text(LIBRARY)
    assert invoke_files(compiler, "lower", paths, False)["code"] == "IO-0001"
    paths[1].write_text(consumer("import Math", "Math::Hidden()"))
    error = invoke_files(compiler, "compile", paths, False)
    assert (error["code"], error["source_index"], error["line"]) == ("NAM-0004", 1, 4)


def test_real_package_struct_layouts(compiler):
    from toolchain.pipeline import compile_package_sources
    root = ROOT / "examples/rcp/src"
    paths = [root / "unknown.rsn", root / "reference.rsn"]
    program = compile_package_sources([(p.read_text(), p) for p in paths]).surface_ast
    raw = lower_program(program)
    for mode, expected in [("lower", raw), ("compile", optimize_program(raw))]:
        doc = invoke_files(compiler, mode, paths)
        assert doc == expected
        assert not validate_program(doc)


def test_long_module_graph(compiler):
    source = "".join(f"module M{i} {{\n import M{i+1}\n}}\n" for i in range(1500))
    assert invoke(compiler, "compile", source + "module M1500 {\n}\n")["functions"] == []
    error = invoke(compiler, "compile", source + "module M1500 {\n import M1499\n}\n", success=False)
    assert error["message"] == "PV-8 CircularImport: M1499 -> M1500 -> M1499"


def test_package_public_entry(compiler, native_runtime_host, tmp_path):
    from toolchain.pipeline import compile_package_sources
    paths = [tmp_path / "train.rsn", tmp_path / "model.rsn"]
    paths[0].write_text(consumer("import crossrun.model", "model::Score(21)"))
    paths[1].write_text("""package crossrun
pub module model {
  pub fn Score(value: int) -> int { return value * 2 }
  pub fn Identity(value: Tensor) -> Tensor { return value }
}
""")
    reference = compile_package_sources([(p.read_text(), p) for p in paths])
    doc = invoke_files(compiler, "compile", paths)
    assert doc == optimize_program(lower_program(reference.surface_ast))
    result = run_ir(doc, binary=native_runtime_host, entry="crossrun.model::Score", inputs={"value": 4},
                    filesystem_read=False, filesystem_write=False)
    assert result.ok and result.calculation_results == {"fn.crossrun.model::Score": 8}


def test_hidden_enum_pattern(compiler):
    source = """module Types {
  export enum Color {
    Red
  }
}
module Consumer {
  fn Score(c: Color) -> int {
    match c {
      Color.Red => return 1
      default => return 0
    }
  }
}
"""
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    error = invoke(compiler, "compile", source, success=False)
    assert (error["code"], error["message"]) == (expected.code, expected.message)


@pytest.mark.parametrize("body, expected", [
    ("""let m: map<string, int> = map {
}
let alias = m
let ok = map.insert(m, "a", 1)
let duplicate = map.insert(alias, "a", 10)
let absent = map.remove(alias, "b")
map.insert(alias, "b", 2)
let first = m["a"]
let removed = map.remove(m, "a")
let gone = map.contains(alias, "a")
map.insert(m, "a", 3)
result = (ok, duplicate, absent, first, removed, gone, alias, m.length)""",
     [True, False, False, 1, True, False, [["b", 2], ["a", 3]], 2]),
    ("""let s: set<int> = set {
}
let alias = s
let ok = set.add(s, 1)
let duplicate = set.add(alias, 1)
set.add(s, 2)
let removed = set.remove(alias, 1)
let absent = set.remove(s, 1)
set.add(s, 1)
result = (ok, duplicate, removed, absent, set.contains(s, 2), alias)""",
     [True, False, True, False, True, [2, 1]]),
    ("""let m = map {
1: 3
2: 4
}
let s = set {
1
2
}
let total = 0
for item in m {
  map.remove(m, item.0)
  map.insert(m, item.0 + 10, item.1)
  total = total + item.1
}
for x in s {
  set.remove(s, x)
  set.add(s, x + 20)
  total = total + x
}
result = (total, m, s)""", [10, [[11, 3], [12, 4]], [21, 22]]),
    ("""let s = set {
0.0
}
let skipped = false && set.remove(s, 0.0)
let duplicate = set.add(s, -0.0)
result = (skipped, duplicate, set.contains(s, -0.0))""", [False, False, True]),
])
def test_collection_operations(compiler, native_runtime_host, body, expected):
    from frontend.computation_ir.interpreter import interpret_program

    source = collection_source(body)
    raw = lower_program(parse(source))
    for mode, doc in [("lower", raw), ("compile", optimize_program(raw))]:
        assert invoke(compiler, mode, source) == doc
        assert not validate_program(doc)
        assert interpret_program(doc).to_dict()["result"] == expected
        result = run_ir(doc, binary=native_runtime_host, limits={"max_managed_bytes": 200000})
        assert result.calculation_results == {"Answer": expected}, result.error_message


@pytest.mark.parametrize("body", [
    "let m = map {\n1: 2\n}\nmap.insert(m, 1)\nresult = m",
    "let m = map {\n1: 2\n}\nmap.insert(m, 1, false)\nresult = m",
    "let m = map {\n1: 2\n}\nresult = map.contains(m, false)",
    "let s = set {\n1\n}\nresult = set.remove(s, false)",
    "let s = set {\n1\n}\nresult = map.remove(s, 1)",
    "let s = set {\n1\n}\nresult = set.unknown(s, 1)",
    "let s = set {\n}\nresult = set.add(s, 1)",
    "let x = [1]\nresult = set.contains(x, 1)",
])
def test_collection_operation_diagnostics(compiler, body):
    source = collection_source(body)
    expected = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics[0]
    for mode in ("lower", "compile"):
        actual = invoke(compiler, mode, source, success=False)
        assert (actual["code"], actual["message"]) == (expected.code, expected.message)


def test_collection_parameter_is_read_only(compiler):
    source = 'module Demo {\n pub fn Test(xs: set<int>) -> bool { return set.contains(xs, 1) }\n}\n'
    assert invoke(compiler, "lower", source) == lower_program(parse(source))
    invalid = source.replace("set.contains", "set.remove")
    assert "CV5-9" in CompilerFrontend.analyze(FrontendRequest(invalid)).diagnostics[0].message
    assert "CV5-9" in invoke(compiler, "compile", invalid, success=False)["message"]


@pytest.mark.parametrize("model", ["linear", "multi", "mlp", "conv", "graph"])
def test_model_compiler_parity(compiler, model):
    from benchmarks.model_suite import SOURCES

    source = SOURCES[model].read_text(encoding="utf-8")
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    raw = lower_program(parse(source))
    assert invoke(compiler, "lower", source) == raw
    native = invoke(compiler, "compile", source)
    assert not validate_program(native)
    assert native == optimize_program(raw)


@pytest.mark.parametrize("expr,code", [
    ('tensor.unlisted(1)', "NATIVE-UNSUPPORTED"),
    ('optimizer.missing(1)', "NATIVE-UNSUPPORTED"),
    ('tensor.full([1])', "TYP-0002"),
    ('tensor.sum(1)', "TYP-0001"),
    ('tensor.relu(tensor.scalar(tensor.zeros([])))', "TYP-0001"),
    ('tensor.grad(tensor.zeros([]), [1])', "TYP-0001"),
    ('optimizer.sgd(tensor.zeros([]), 2, 0.1)', "TYP-0001"),
    ('optimizer.sgd(tensor.zeros([]), tensor.zeros([]))', "TYP-0002"),
    ('tensor.reshape(tensor.zeros([]), [false])', "TYP-0001"),
    ('tensor.save(tensor.zeros([]), "test.rstensor", 1)', "TYP-0001"),
    ('tensor.create([["x"]])', "TYP-0001"),
    ('tensor.matmul(1, 2)', "TYP-0001"),
])
def test_model_diagnostics(compiler, expr, code):
    error = invoke(compiler, "compile", program(expr), success=False)
    assert error["code"] == code and error["line"] == 3


@pytest.mark.parametrize("expr,code", [
    ("tensor.matmul(tensor.zeros([2,2]),tensor.zeros([3,1]))", "TSF-008"),
    ("tensor.grad(tensor.zeros([]), [tensor.zeros([])])", "AD-003"),
    ("tensor.log(tensor.create([-1.0]))", "TSF-010"),
    ("tensor.log(tensor.create([0.0]))", "TSF-010"),
    ("tensor.divide(tensor.create([1.0]), 0.0)", "TSF-012"),
])
def test_model_runtime_diagnostics(compiler, native_runtime_host, expr, code):
    source = program(expr)
    for ir in (invoke(compiler, "compile", source), optimize_program(lower_program(parse(source)))):
        outcome = run_ir(ir, binary=native_runtime_host)
        assert not outcome.ok and outcome.error_code == code


def test_model_builder_types(compiler):
    source = program("b.finish()").replace("result =", 'let b = array.builder()\n    b.append(1)\n    result =')
    assert invoke(compiler, "compile", source) == optimize_program(lower_program(parse(source)))
    for bad in ('b.append("x")', 'b.append(b)', 'b.append()', 'b.finish(1)'):
        error = invoke(compiler, "compile", source.replace("result =", bad + "\n    result ="), success=False)
        assert error["code"] == "TYP-0001"


def test_model_operation_contracts(compiler):
    from benchmarks.model_suite import SOURCES, TRAINABLE
    from frontend.tensor.operations import SIGNATURES
    from frontend.tensor.optimizers import OPTIMIZER_SIGNATURES

    manifest = json.loads((ROOT / "contracts/tensor_function_manifest.json").read_text())["functions"]
    seen = set()
    for model in TRAINABLE:
        pending = [invoke(compiler, "compile", SOURCES[model].read_text())]
        while pending:
            node = pending.pop()
            if isinstance(node, list):
                pending.extend(node)
            if not isinstance(node, dict):
                continue
            pending.extend(node.values())
            if node.get("op") not in {"call_tensor", "call_optimizer"}:
                continue
            name = node["function_id"]
            seen.add(name)
            count = len(node["arguments"])
            if node["op"] == "call_tensor":
                assert manifest[name]["callable"] and manifest[name]["function_id"] == name
                if name in SIGNATURES:
                    low, high = SIGNATURES[name].limits
                    assert low <= count <= high
            else:
                assert name == "optimizer.sgd" and count == OPTIMIZER_SIGNATURES[name]
    assert len(seen) == 26


@pytest.mark.parametrize("expr", [
    "optimizer.sgd(w, g, 0.1)", "tensor.grad(w, [w])[0]", 'tensor.load("w.rstensor")',
])
def test_model_tensor_helpers(compiler, expr):
    source = f"module Sample {{\n  fn Step(w: Tensor, g: Tensor) -> Tensor {{\n    return {expr}\n  }}\n}}\n"
    assert invoke(compiler, "compile", source) == optimize_program(lower_program(parse(source)))


@pytest.mark.parametrize("expr", [
    "tensor.create([[1.0], [2.0, 3.0]])",
    "tensor.create([])",
    'tensor.create([2], "invalid")',
    "tensor.softmax(tensor.create([1]), 3)",
    "tensor.reshape(tensor.create([1]), [2,1])",
    "tensor.reshape(tensor.create([1]), [-1,-1])",
    "tensor.matmul(tensor.create([1]), tensor.create([1]))",
    "tensor.relu(1)",
])
def test_model_literal_diagnostics(compiler, expr):
    source = program(expr)
    expected, = CompilerFrontend.analyze(FrontendRequest(source)).diagnostics
    for mode in ("lower", "compile"):
        error = invoke(compiler, mode, source, success=False)
        assert (error["code"], error["message"]) == (expected.code, expected.message)


@pytest.mark.parametrize("model", ["linear", "multi", "mlp", "conv"])
def test_model_tape_lifetime(compiler, native_runtime_host, tmp_path, model):
    from benchmarks.model_suite import SOURCES

    ir = invoke(compiler, "compile", SOURCES[model].read_text())
    for limit in (32, 1):
        outcome = run_ir(ir, binary=native_runtime_host, cwd=tmp_path, entry="Fit",
                         inputs=dict(steps=128, resume=False),
                         limits=dict(max_live_tensors=48, max_autograd_nodes=limit))
        if limit == 1:
            assert not outcome.ok and outcome.error_code == "AD-005"
        else:
            assert outcome.ok, outcome.error_message


@pytest.mark.parametrize("expr,code", [
    ("graph.other()", "NATIVE-UNSUPPORTED"),
    ("relation.other([])", "NATIVE-UNSUPPORTED"),
    ("graph.summarize([], [], [])", "GRAPH-002"),
    ("graph.summarize(1, [], [], 0, 1, 1, 10)", "GRAPH-003"),
    ("graph.summarize([], false, [], 0, 1, 1, 10)", "GRAPH-003"),
    ("graph.summarize([], [], [false], 0, 1, 1, 10)", "GRAPH-003"),
    ("graph.summarize([], [], [1], 0, 1, 1, true)", "GRAPH-003"),
    ("graph.summarize([], [], [1], 0, 1, 1, 10).all_paths", "TYP-0001"),
    ("!graph.summarize([], [], [1], 0, 1, 1, 10).work", "TYP-0001"),
    ('relation.sort_by([], "key")', "REL-002"),
    ('relation.sort_by([], "key", 0)', "REL-003"),
    ('relation.sort_by([1], "key", false)', "REL-003"),
    ('relation.sort_by([], 1, false)', "REL-003"),
    ("int(false)", "TYP-0001"),
])
def test_model_graph_diagnostics(compiler, expr, code):
    diagnostic = invoke(compiler, "compile", program(expr), success=False)
    assert diagnostic["code"] == code and diagnostic["line"] == 3


def test_model_summary_fields(compiler, native_runtime_host):
    source = """module Check {
  calculation Answer {
    let x = graph.summarize([], [], [0], 0, 0, 1, 100)
    if x.admitted && !x.resource_limit && x.work >= 0 {
      result = (x.status, x.dependencies.length, x.proof_path.length)
    } else {
      result = ("LIMIT", 0, 0)
    }
  }
}
"""
    ir = invoke(compiler, "compile", source)
    assert ir == optimize_program(lower_program(parse(source)))
    run = run_ir(ir, binary=native_runtime_host)
    assert run.ok and list(run.calculation_results.values()) == [["UNKNOWN", 0, 0]]


def test_model_object_field_and_sort(compiler, native_runtime_host):
    source = """module Check {
  struct Row {
    object: int
    id: int
  }
  calculation Answer {
    let rows = [Row { object: 1, id: 9 }, Row { object: 1, id: 8 }, Row { object: 2, id: 7 }]
    let ordered = relation.sort_by(rows, "object", true)
    result = [ordered[0].object, ordered[1].id, ordered[2].id]
  }
}
"""
    ir = invoke(compiler, "compile", source)
    assert ir == optimize_program(lower_program(parse(source)))
    run = run_ir(ir, binary=native_runtime_host)
    assert run.ok and list(run.calculation_results.values()) == [[2, 9, 8]]
    bad = source.replace('"object"', '"missing"')
    assert invoke(compiler, "compile", bad, success=False)["code"] == "REL-003"
    assert invoke(compiler, "compile", program("object"), success=False)["code"] == "NATIVE-UNSUPPORTED"


@pytest.mark.parametrize("expr", ["int(3 / 2)", "int(-3.75)", "int(5)"])
def test_model_numeric_cast(compiler, expr):
    source = program(expr)
    raw = lower_program(parse(source))
    assert invoke(compiler, "lower", source) == raw
    assert invoke(compiler, "compile", source) == optimize_program(raw)


@pytest.mark.parametrize("expr", [
    'tensor.random_normal([2], 0.0, 1.0, 11, 0, "f64")',
    'tensor.random_uniform([2], 0.0, 1.0, 11, 1, "f64")',
    'tensor.narrow(w, 0, 0, 1)', 'tensor.gather(w, tensor.random_permutation(2, 1, 0), 0)',
    'tensor.cast(w, "f64")', 'tensor.transpose(w, 0, 1)', 'tensor.argmax(w, 1)',
    'tensor.add(w, w)', 'tensor.sqrt(tensor.exp(w))',
])
def test_model_batch_ir(compiler, expr):
    source = f"module Sample {{\n fn Step(w: Tensor) -> Tensor {{\n return {expr}\n }}\n}}\n"
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    assert invoke(compiler, "compile", source) == optimize_program(lower_program(parse(source)))
    op = expr.split("(")[0]
    for invalid in (op + "()", op + '(true, false, false, false, false, false, false)'):
        assert invoke(compiler, "compile", source.replace(expr, invalid), success=False)["code"]


@pytest.mark.parametrize("operation", [
    "tensor.sigmoid(x)", "tensor.tanh(x)", "tensor.gelu(x)",
    "tensor.leaky_relu(x, 0.2)", "tensor.clip(x, -0.6, 0.9)",
    "tensor.dropout(x, 0.4, true, 11, 3)", "tensor.dropout(x, 0.4, false, 11, 3)",
    "tensor.log_softmax(x)", "tensor.cross_entropy(x, t)",
    "tensor.linear(x, t, t)", "tensor.norm(x, 2)",
])
def test_model_neural_gradient(compiler, native_runtime_host, operation):
    source = """module Grad {
  pub fn Probe(values: [[float]]) -> [[float]] {
    let x = tensor.parameter(tensor.create(values, "f64"))
    let t = tensor.create([[0.3, 0.7], [1.0, 0.0]], "f64")
    let y = OP
    let loss = tensor.sum(tensor.multiply(y, y))
    return tensor.to_array(tensor.grad(loss, [x])[0])
  }
}
""".replace("OP", operation)
    if not operation.startswith(("tensor.linear(", "tensor.cross_entropy(")):
        source = "".join(line for line in source.splitlines(True) if "let t =" not in line)
    assert CompilerFrontend.analyze(FrontendRequest(source)).ok
    ir = invoke(compiler, "compile", source)
    assert ir == optimize_program(lower_program(parse(source)))
    assert not validate_program(ir)
    invalid = source.replace(operation, operation.split("(")[0] + "()")
    assert invoke(compiler, "compile", invalid, success=False)["code"] == "TYP-0002"
    scalar = source.replace("-> [[float]]", "-> float").replace(
        "tensor.to_array(tensor.grad(loss, [x])[0])", "tensor.scalar(loss)")
    forward = invoke(compiler, "compile", scalar)
    values = [[-0.8, 0.3], [0.5, 1.3]]

    def probe(program):
        result = run_ir(program, binary=native_runtime_host, entry="Probe", inputs={"values": values})
        assert result.ok, result.error_message
        return result.calculation_results["fn.Grad::Probe"]

    gradient = probe(ir)
    h = 1e-5
    for i in range(2):
        for j in range(2):
            old = values[i][j]
            values[i][j] = old + h
            plus = probe(forward)
            values[i][j] = old - h
            minus = probe(forward)
            values[i][j] = old
            assert gradient[i][j] == pytest.approx((plus-minus)/(2*h), abs=1e-7)
