# Override annotations in a silent dependency

Checking a caller solves the dependency's method signature, but explicit-any
filtering must not add inherited-signature demands when that module is silent.

## Files

`a.py`:
```python
from b import Child
Child().f(1)
```

`b.py`:
```python
from typing import Any, override
from c import Base

class Child(Base):
    @override
    def f(self, value: Any) -> Any:
        return value
```

`c.py`:
```python
from typing import Any

class Base:
    def f(self, value: Any) -> Any:
        return value
```

## Check `a.py`

```expected
a: Solutions
b: Answers
c: Answers

(27 builtin demands hidden)
a -> b::Exports(is_special_export)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("Child"))
  b -> c::Exports(is_special_export)
a -> b::KeyClassMro(ClassDefId(3986537831753784))
  b -> c::Exports(export_exists)
  b -> c::Exports(is_implicit_reexport)
  b -> c::Exports(get_deprecated)
  b -> c::KeyExport(Name("Base"))
  b -> c::KeyClassBaseType(ClassDefId(2901804541958901))
  b -> c::KeyClassMetadata(ClassDefId(2901804541958901))
  b -> c::KeyClassMetadata(ClassDefId(2901804541958901))
  b -> c::KeyClassMro(ClassDefId(2901804541958901))
a -> b::KeyClassMetadata(ClassDefId(3986537831753784))
a -> b::KeyAbstractClassCheck(ClassDefId(3986537831753784))
  b -> c::KeyAbstractClassCheck(ClassDefId(2901804541958901))
a -> b::KeyClassSynthesizedFields(ClassDefId(3986537831753784))
a -> b::KeyClassMro(ClassDefId(3986537831753784))
a -> c::KeyClassSynthesizedFields(ClassDefId(2901804541958901))
a -> b::KeyClassField(ClassDefId(3986537831753784), Name("f"))
  b -> c::KeyClassField(ClassDefId(2901804541958901), Name("f"))
```
