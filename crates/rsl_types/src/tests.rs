use super::*;
use rsl_diagnostics::{SourceFile, render_diagnostics_plain};

/// Returns the messages of the checker.
fn messages(source: &str) -> Vec<String> {
    let output = check_source(source);
    let diagnostics = output.diagnostics.diagnostics();
    diagnostics.iter().map(|it| it.message.clone()).collect()
}

/// Checks the body of a function that receives `x: str | None` and `c`.
fn body(lines: &str) -> Vec<String> {
    let lines = lines.replace('\n', "\n    ");
    messages(&format!(
        "def f(x: str | None, c, xs: list[int]):\n    {lines}\n"
    ))
}

#[test]
fn accepts_annotated_function() {
    let source = "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(1, 2))\n";
    let output = check_source(source);
    assert!(!output.diagnostics.has_errors());
}

#[test]
fn accepts_any_flow_as_cast() {
    let source = "x = \"hi\"\nn: int = 1\nn = x\n";
    let output = check_source(source);
    assert!(!output.diagnostics.has_errors());
}

#[test]
fn rejects_return_mismatch() {
    let source = "def add(a: int, b: int) -> int:\n    return \"hi\"\n";
    let output = check_source(source);
    assert!(output.diagnostics.has_errors());
    let file = SourceFile::new("bad.rspy", source);
    insta::assert_snapshot!(render_diagnostics_plain(
        &file,
        output.diagnostics.diagnostics()
    ));
}

#[test]
fn a_check_removes_none() {
    for source in [
        "if x is None:\n    return\ny: str = x",
        "if x is not None:\n    y: str = x",
        "if not x:\n    return\ny: str = x",
        "if x == None:\n    x = \"a\"\ny: str = x",
        "assert x\ny: str = x",
        "y: str = x or \"a\"",
        "y: str = x if x else \"a\"",
        "y: bool = x is not None and x.isdigit()",
        "y: bool = x is None or x.isdigit()",
        "while x is None:\n    x = c\ny: str = x",
        "for i in xs:\n    if x is None:\n        continue\n    y: str = x",
        "if c:\n    x = \"a\"\nelif x is None:\n    raise ValueError()\ny: str = x",
        "try:\n    x = \"a\"\nexcept ValueError:\n    return\ny: str = x",
        "if not isinstance(x, str):\n    return\ny: str = x",
        "y: list[str] = [x for i in xs if x]",
        "while x is None:\n    x = c\nelse:\n    pass\ny: str = x",
        "for i in xs:\n    pass\nelse:\n    x = \"a\"\ny: str = x",
        "while c:\n    pass\nelse:\n    if x is None:\n        return\n    y: str = x",
        "for i in xs:\n    if x is None:\n        break\nelse:\n    x = \"a\"\n    y: str = x",
    ] {
        assert_eq!(body(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn none_comes_back() {
    let expected = "cannot assign `str | None` to annotated name `y: str`";
    for source in [
        "y: str = x",
        "if c:\n    x = \"a\"\ny: str = x",
        "if x is None:\n    pass\ny: str = x",
        "if x:\n    pass\ny: str = x",
        "if x is None or c:\n    return\nx = x if c else None\ny: str = x",
        "if x is None:\n    return\nfor i in xs:\n    y: str = x\n    x = None",
        "while x is None:\n    if c:\n        break\n    x = c\ny: str = x",
        "try:\n    x = \"a\"\nexcept ValueError:\n    pass\ny: str = x",
        "if x is None:\n    return\nwhile c:\n    x = c\ny: str = x",
        "while x is None:\n    if c:\n        break\n    x = c\nelse:\n    pass\ny: str = x",
        "if x is None:\n    return\nfor i in xs:\n    x = None\nelse:\n    pass\ny: str = x",
        "if x is None:\n    return\nfor i in xs:\n    if c:\n        break\nelse:\n    x = None\ny: str = x",
        "if x is None:\n    return\nwhile c:\n    if c:\n        break\nelse:\n    x = None\ny: str = x",
        "for i in xs:\n    if x is None:\n        break\nelse:\n    x = \"a\"\ny: str = x",
    ] {
        assert_eq!(body(source), [expected], "{source}");
    }
}

#[test]
fn nested_functions_do_not_inherit_checks() {
    let source = "if x is None:\n    return\ndef g() -> str:\n    return x\nx = None";
    assert_eq!(
        body(source),
        ["expected return type `str`, found `str | None`"]
    );
    // Another function may have changed the name.
    let source = "x: str | None = None\ndef g():\n    global x\n    x = \"a\"\ng()\n\
                  if x is None:\n    g()\n    z: None = x\n";
    assert_eq!(
        messages(source),
        ["cannot assign `str | None` to annotated name `z: None`"]
    );
}

#[test]
fn optional_values_need_a_check() {
    for (source, what) in [
        ("x.upper()", "`x`"),
        ("x[0]", "`x`"),
        ("x + \"a\"", "`x`"),
        ("for i in x:\n    pass", "`x`"),
        ("{\"a\": 1}.get(\"a\") + 1", "this value"),
    ] {
        let found = body(source);
        assert_eq!(found.len(), 1, "{source}: {found:?}");
        assert!(
            found[0].starts_with(&format!("{what} may be `None`")),
            "{found:?}"
        );
    }
    for source in ["x == \"a\"", "print(x)", "f\"{x}\"", "x in [None]"] {
        assert_eq!(body(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn elements_are_checked() {
    for source in [
        "xs.append(1)\nxs[0] = 2\nxs.extend([3])\nxs += [4]\ny: int = xs.pop()",
        "d: dict[str, list[int]] = {}\nd[\"a\"] = []\nd[\"a\"].append(1)",
        "y: list[int | None] = xs",
        "y: list = xs\nz: list[int] = y",
        "y: tuple[int, str] = (1, \"a\")\nz: tuple[int | str, ...] = y",
        "d = {str(i): i for i in xs}\ny: dict[str, int] = d",
        "y: dict[str, Any] = {\"a\": 1, \"b\": [1]}",
        "y: list[int] = sorted(xs) + [1 for i in xs]",
    ] {
        assert_eq!(body(source), Vec::<String>::new(), "{source}");
    }
    for source in [
        "xs.append(\"a\")",
        "xs[0] = None",
        "xs.extend([\"a\"])",
        "xs += [\"a\"]",
        "y: str = xs[0]",
        "for i in xs:\n    y: str = i",
        "for i, (a, b) in enumerate([(1, \"a\")]):\n    y: int = b",
        "y: list[str] = [i for i in xs]",
        "y: tuple[int, int] = (1, 2, 3)",
        "y: dict[str, int] = {1: 1}",
        "d: dict[str, int] = {}\nd[\"a\"] += 1.5",
    ] {
        assert_eq!(body(source).len(), 1, "{source}: {:?}", body(source));
    }
}

#[test]
fn fields_are_checked() {
    let prelude = "from dataclasses import dataclass, field
import json
@dataclass
class Base:
    id: int
@dataclass
class User(Base):
    name: str
    boss: User | None = None
    tags: list[str] = field(default_factory=list)
    hits: int = field(init=False, default=0)
def test(u: User, other):
    ";
    let check = |source: &str| -> Vec<String> {
        let source = format!("{prelude}{}", source.replace('\n', "\n    "));
        let checked = check_source(&source);
        let found = checked.diagnostics.diagnostics().iter();
        found.map(|found| found.message.clone()).collect()
    };
    for source in [
        "u.id = 1\nu.name = other\nu.boss = None\nu.extra = 1",
        "x: int = u.id\ny: str = u.tags[0]",
        "User(1, \"a\", tags=[\"b\"])\nUser(id=1, name=\"a\", boss=u)",
        "if u.boss is not None:\n    u.boss.name.upper()",
        "y: list[User] = json.loads(\"\", list[User])",
        "y: User | None = json.loads(\"\", User | None)",
        "json = other\ny: int = json.loads(\"\", User)",
    ] {
        assert_eq!(check(source), Vec::<String>::new(), "{source}");
    }
    for source in [
        "u.id = \"a\"",
        "u.id += 1.5",
        "y: str = u.id",
        "u.tags.append(1)",
        "u.boss.name",
        "User(\"a\", \"b\")",
        "User(1, \"a\", boss=5)",
        "if u.boss is not None:\n    other.boss = None\n    u.boss.name",
        "y: list[int] = json.loads(\"\", list[User])",
    ] {
        assert_eq!(check(source).len(), 1, "{source}: {:?}", check(source));
    }
}

/// Classes for the checks of members and arguments.
const ANIMALS: &str = "from dataclasses import dataclass, field
class Animal:
    legs: int = 4
    def __init__(self, name: str, *, age: int = 0):
        self.name = name
        self.age = age
    def feed(self, food: str, times: int = 1) -> str:
        return self.sound() + food * times
    @property
    def title(self):
        return self.name
    @staticmethod
    def make(name):
        return Animal(name)
class Dog(Animal):
    def sound(self) -> str:
        return \"w\"
    def bark(self, *times, **options):
        self.barked = True
class Loose:
    def __getattr__(self, name):
        return name
@dataclass
class Point:
    x: int
    y: int = 0
    tags: list[str] = field(default_factory=list)
    other: int = field(repr=False)
def test(a: Animal, d: Dog, p: Point, s: str, xs: list[int], c):
    ";

fn animals(source: &str) -> Vec<String> {
    messages(&format!("{ANIMALS}{}\n", source.replace('\n', "\n    ")))
}

#[test]
fn unknown_members_are_found() {
    for (source, ty, name) in [
        ("a.nmae", "Animal", "nmae"),
        ("a.run()", "Animal", "run"),
        ("d.run()", "Dog", "run"),
        ("d.legz += 1", "Dog", "legz"),
        ("p.z", "Point", "z"),
        ("s.uper()", "str", "uper"),
        ("xs.push(1)", "list[int]", "push"),
        ("for x in xs:\n    x.foo", "int", "foo"),
        ("v = Dog(\"a\")\nv.run()", "Dog", "run"),
        (
            "v = Dog(\"a\")\nif c:\n    v = Dog(\"b\")\nv.run()",
            "Dog",
            "run",
        ),
        ("if isinstance(a, Dog):\n    a.run()", "Dog", "run"),
        (
            "try:\n    a.run()\nexcept ValueError:\n    pass",
            "Animal",
            "run",
        ),
    ] {
        let expected = format!("`{ty}` object has no attribute `{name}`");
        assert_eq!(animals(source), [expected], "{source}");
    }
}

#[test]
fn members_that_may_exist_are_accepted() {
    for source in [
        "a.name + a.title\na.legs\na.make(\"x\").anything\na.__class__",
        // Only subclasses define these.
        "a.sound()\na.barked",
        "a.extra = 1\na.extra\nd.extra",
        "c.extra = 1\na.extra",
        "(a.left, c) = (1, 2)\na.left",
        "if hasattr(a, \"wings\"):\n    a.wings",
        "setattr(a, \"wings\", 2)\na.wings",
        "setattr(a, c, 2)\na.wings",
        "setattr(c, c, 2)\np.wings",
        "try:\n    a.wings\nexcept (KeyError, AttributeError):\n    pass",
        "with raises(AttributeError):\n    a.wings",
        "v = Loose()\nv.anything",
        "v = a\nv = c\nv.anything",
        "v = Dog(\"a\")\nfor x in xs:\n    v.anything if c else 1\n    v = c",
        "v = Dog(\"a\")\ndef g():\n    nonlocal v\n    v = c\ng()\nv.anything",
        "if isinstance(a, c.Cat):\n    a.anything",
        "if isinstance(a, (Dog, c)):\n    a.anything",
        "x = \"a\"\nx.anything",
    ] {
        assert_eq!(animals(source), Vec::<String>::new(), "{source}");
    }
    for source in [
        "from app import Base\nclass A(Base):\n    pass\nA().anything",
        "import web\nclass A(web.App):\n    pass\nA().anything",
        "@c\nclass A:\n    pass\ndef f(a: A):\n    a.anything",
        "class A:\n    pass\ndef f():\n    class A:\n        def g(self):\n            self.h()",
        "class E(ValueError):\n    pass\nE(\"a\").args\nE(\"a\").message",
        "class A:\n    pass\nu = A()\ndef f(c):\n    for i in c:\n        if i:\n            u.h\n        u = c",
        "class A:\n    pass\nu = A()\ndef f(u):\n    u.h",
        "class A:\n    pass\nu = A()\ndef f():\n    global u\n    u = 1\ndef g():\n    u.h",
        "class B:\n    def f(self):\n        self.h()\nclass C:\n    def h(self):\n        pass\nclass D(B, C):\n    pass",
    ] {
        assert_eq!(messages(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn module_level_objects_are_known_in_functions() {
    let source = "class A:\n    def f(self, n: int):\n        pass\nu = A()\n\
                  def g():\n    u.h()\ndef h():\n    u.f(\"a\")\n";
    assert_eq!(
        messages(source),
        [
            "`A` object has no attribute `h`",
            "argument 1 of `A.f` expects `int`, found `str`"
        ]
    );
}

#[test]
fn arguments_are_counted() {
    for source in [
        "a.feed(\"a\")\na.feed(\"a\", 2)\na.feed(times=2, food=\"a\")",
        "d.bark()\nd.bark(1, 2, loud=True)",
        "a.feed(*c)\na.feed(**c)",
        "Dog(\"a\", age=1)\nPoint(1, other=2)",
        "try:\n    a.feed()\nexcept TypeError:\n    pass",
        "a.feed = c\n[v.feed() for v in c]",
    ] {
        assert_eq!(animals(source), Vec::<String>::new(), "{source}");
    }
    for (source, expected) in [
        ("a.feed()", "`Animal.feed` is missing argument `food`"),
        ("d.feed()", "`Animal.feed` is missing argument `food`"),
        (
            "a.feed(\"a\", 1, 2)",
            "`Animal.feed` takes 2 positional arguments, got 3",
        ),
        (
            "a.feed(\"a\", food=\"b\")",
            "`Animal.feed` got argument `food` twice",
        ),
        (
            "a.feed(\"a\", time=2)",
            "`Animal.feed` has no parameter `time`",
        ),
        (
            "d.feed(1)",
            "argument 1 of `Animal.feed` expects `str`, found `int`",
        ),
        ("Dog()", "`Dog` is missing argument `name`"),
        ("Dog(\"a\", 1)", "`Dog` takes 1 positional argument, got 2"),
        ("Point(1)", "`Point` is missing argument `other`"),
    ] {
        assert_eq!(animals(source), [expected], "{source}");
    }
}

#[test]
fn starred_targets_get_lists() {
    for source in [
        "a, *rest = xs\nz: list[int] = rest\nw: int = a",
        "*init, last = xs\nz: list[int] = init\nw: int = last",
        "first, *rest = (1, \"a\", 2.5)\nz: list[str | float] = rest\nw: int = first",
        "a, *b, c = (1, 2, 3, \"x\")\nz: list[int] = b\nw: str = c",
        "for a, *b in [(1, 2, 3)]:\n    z: list[int] = b",
        "z: list[list[int]] = [b for a, *b in [(1, 2, 3)]]",
        "(a, *b), c = ([1, 2], 3), 4\nz: list[int] = c",
        "a, *b = c",
    ] {
        assert_eq!(body(source), Vec::<String>::new(), "{source}");
    }
    for (source, expected) in [
        (
            "for a, *b in [(1, 2, 3)]:\n    bad: list[str] = b",
            "cannot assign `list[int]` to annotated name `bad: list[str]`",
        ),
        (
            "rest: int\nfirst, *rest = xs",
            "cannot assign `list[int]` to annotated name `rest: int`",
        ),
        (
            "bad: int\nfirst, *rest = (1, \"a\")\nfor a, *b in [(1, \"a\")]:\n    bad = b",
            "cannot assign `list[str]` to annotated name `bad: int`",
        ),
    ] {
        assert_eq!(body(source), [expected], "{source}");
    }
}

#[test]
fn starred_names_are_bound() {
    // A name bound only by `*rest` is a local of the function, not an undefined name.
    let source = "def g(xs):\n    first, *rest = xs\n    return rest\n";
    assert_eq!(messages(source), Vec::<String>::new());
    let source = "for _, *tail in [(1, 2)]:\n    pass\nprint(tail)\n";
    assert_eq!(messages(source), Vec::<String>::new());
}

#[test]
fn displays_with_stars_have_types() {
    for source in [
        "a: list[int] = [*xs, 1]",
        "a: list[int] = [0, *xs, *xs]",
        "a: list[str] = [\"a\", *\"bc\"]",
        "a: set[int] = {*xs, 1}",
        "a: tuple[int, int, int] = (1, *(2, 3))",
        "a: tuple[int, ...] = (*xs, 1)",
        "a: dict[str, int] = {**{\"a\": 1}, \"b\": 2}",
        "a: dict[str, int] = {\"b\": 2, **{\"a\": 1}}",
        "a = [*c]\nb: list[int] = [1]\nb = a",
    ] {
        assert_eq!(body(source), Vec::<String>::new(), "{source}");
    }
    for (source, expected) in [
        (
            "a: list[str] = [*xs]",
            "cannot assign `list[int]` to annotated name `a: list[str]`",
        ),
        (
            "a: tuple[int, int] = (1, *(2, 3))",
            "cannot assign `tuple[int, int, int]` to annotated name `a: tuple[int, int]`",
        ),
        (
            "a: dict[str, str] = {**{\"a\": 1}}",
            "cannot assign `dict[str, int]` to annotated name `a: dict[str, str]`",
        ),
        (
            "a = [*x]",
            "`x` may be `None`, its type is `str | None`; check `is not None` first",
        ),
    ] {
        assert_eq!(body(source), [expected], "{source}");
    }
}

#[test]
fn new_method_results_are_checked() {
    for source in [
        "y: tuple[str, str, str] = 'a'.rpartition('b')\n",
        "y: list[str] = 'a b'.rsplit()\n",
        "y: str = 'a'.expandtabs()\n",
        "y: bool = 'a'.isidentifier()\n",
        "y: bytes = (5).to_bytes(2)\n",
        "y: tuple[int, int] = (1.5).as_integer_ratio()\n",
        "y: str = (1.5).hex()\n",
        "y: bytes = b'ab'.title()\n",
        "y: bool = b'ab'.isascii()\n",
    ] {
        assert_eq!(messages(source), Vec::<String>::new(), "{source}");
    }
    assert_eq!(
        messages("y: str = 'a'.rindex('b')\n"),
        ["cannot assign `int` to annotated name `y: str`"]
    );
    assert_eq!(
        messages("y: str = (5).to_bytes(2)\n"),
        ["cannot assign `bytes` to annotated name `y: str`"]
    );
    assert_eq!(
        messages("y: int = (1.5).hex()\n"),
        ["cannot assign `str` to annotated name `y: int`"]
    );
}
