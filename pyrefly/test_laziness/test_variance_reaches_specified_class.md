# Variance inference reaching a class with specified variance

`a` defines `Wrapper[T]`, whose variance is inferred, and returns
`Wrapper[int]` as `Wrapper[object]`, which needs that variance. `Wrapper`
mentions `Box[T]` from `b`, and `Box` declares its type parameter covariant.

The variance of `Box` is specified, so variance inference uses it without
walking the bases and fields of `Box`. No superfluous demands.

## Files

`a.py`:
```python
from b import Box
class Wrapper[T]:
    def unwrap(self) -> Box[T]: ...
def f(w: Wrapper[int]) -> Wrapper[object]:
    return w
```

`b.py`:
```python
from typing import Generic, TypeVar
from c import compute
T_co = TypeVar("T_co", covariant=True)
class Box(Generic[T_co]):
    def bar(self):
        return compute()
```

`c.py`:
```python
def compute() -> int: return 42
```

## Check `a.py`

```expected
a: Solutions
b: Answers
c: Exports

(24 builtin demands hidden)
a -> b::Exports(is_special_export)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("Box"))
  b -> c::Exports(is_special_export)
a -> b::KeyTParams(ClassDefId(134393708729642))
a -> b::KeyClassMetadata(ClassDefId(134393708729642))
a -> types::KeyClassMetadata(ClassDefId(2090790949556372))
a -> types::KeyClassBaseType(ClassDefId(2090790949556372))
a -> types::KeyClassMro(ClassDefId(2090790949556372))
a -> types::KeyClassMetadata(ClassDefId(2576734046410283))
a -> types::KeyClassBaseType(ClassDefId(2576734046410283))
a -> types::KeyClassMro(ClassDefId(2576734046410283))
a -> types::KeyClassSynthesizedFields(ClassDefId(2576734046410283))
```
