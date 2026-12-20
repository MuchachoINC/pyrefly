# Annotate with a bare generic class whose type parameter has a bound

Annotating with `G` gives it type arguments for its type parameters, which needs the
parameters but not their bounds: a bare `G` takes no type argument that the bound would
have to accept.

## Files

`a.py`:
```python
from b import G
x: G
```

`b.py`:
```python
from c import Bound

class G[T: Bound]:
    pass
```

`c.py`:
```python
class Bound:
    x: int = 1
```

## Check `a.py`

```expected
a: Solutions
b: Answers
c: Exports

(32 builtin demands hidden)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("G"))
  b -> c::Exports(is_special_export)
a -> b::KeyTParams(ClassDefId(4158552301030539))
```
