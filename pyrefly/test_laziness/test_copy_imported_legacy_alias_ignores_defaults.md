# Copy an imported implicit alias whose type parameters have legacy defaults

Copying an alias does not define one, so the module does not check its type parameters' defaults,
and does not compute them.

## Files

`a.py`:
```python
from b import GoodAlias

def f() -> None:
    local = GoodAlias
```

`b.py`:
```python
from typing import TypeAlias
from typing_extensions import TypeVar
from c import Default
T1 = TypeVar("T1", default=Default)
T2 = TypeVar("T2", default=T1)
GoodAlias: TypeAlias = dict[T1, T2]
```

`c.py`:
```python
class Default:
    y: int = 2
```

## Check `a.py`

```expected
a: Solutions
b: Answers
c: Exports

(24 builtin demands hidden)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("GoodAlias"))
  b -> c::Exports(is_special_export)
```
