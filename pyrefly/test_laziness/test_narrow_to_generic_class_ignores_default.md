# Narrow to a generic class whose type parameter has a default

Narrowing with a class as the target (`isinstance(x, Foo)`) fills in the class's type parameters
with their gradual forms rather than their defaults, so the default is not needed.

## Files

`a.py`:
```python
from b import Foo

def f(x: object) -> None:
    if isinstance(x, Foo):
        pass
```

`b.py`:
```python
from c import Default

class Foo[T = Default]:
    pass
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
c: Nothing

(136 builtin demands hidden)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("Foo"))
a -> b::KeyClassMetadata(ClassDefId(2846146646163701))
a -> b::KeyTParams(ClassDefId(2846146646163701))
```
