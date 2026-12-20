# Construct a class with an explicit type argument for a parameter that has a default

Constructing `Foo[int]()` gives the parameter a type argument, so the parameter's default is not
needed.

## Files

`a.py`:
```python
from b import Foo

x = Foo[int]()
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

(14 builtin demands hidden)
a -> b::Exports(is_special_export)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("Foo"))
a -> b::KeyTParams(ClassDefId(2846146646163701))
a -> b::KeyClassMro(ClassDefId(2846146646163701))
a -> b::KeyClassMetadata(ClassDefId(2846146646163701))
a -> b::KeyAbstractClassCheck(ClassDefId(2846146646163701))
a -> b::KeyClassSynthesizedFields(ClassDefId(2846146646163701))
```
