# Import ABC subclass instantiated

`a` instantiates `Foo` from `b`. `Foo` extends `ABC`, so instantiating it
checks `Foo` for unimplemented abstract methods.

Whether `bar` is abstract is decided from its definition, so the check
does not infer the return type of `bar`, and `c` is not solved beyond the
exports that binding `b` needs. No superfluous demands.

## Files

`a.py`:
```python
from b import Foo
f = Foo()
```

`b.py`:
```python
from abc import ABC
from c import compute
class Foo(ABC):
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

(114 builtin demands hidden)
a -> b::Exports(is_special_export)
a -> b::Load(module_exists)
a -> b::Exports(export_exists)
a -> b::Exports(is_implicit_reexport)
a -> b::Exports(get_deprecated)
a -> b::KeyExport(Name("Foo"))
  b -> abc::Exports(is_special_export)
  b -> c::Exports(is_special_export)
a -> b::KeyClassMro(ClassDefId(2846146646163701))
  b -> abc::Exports(export_exists)
  b -> abc::Exports(is_implicit_reexport)
  b -> abc::Exports(get_deprecated)
  b -> abc::KeyExport(Name("ABC"))
    abc -> _typeshed::Exports(is_special_export)
  b -> abc::KeyClassBaseType(ClassDefId(2697262749558013))
  b -> abc::KeyClassMetadata(ClassDefId(2697262749558013))
  b -> abc::KeyClassMetadata(ClassDefId(2697262749558013))
  b -> abc::KeyClassMetadata(ClassDefId(2118470673090911))
  b -> abc::KeyClassBaseType(ClassDefId(2118470673090911))
  b -> abc::KeyClassMro(ClassDefId(2118470673090911))
  b -> abc::KeyClassMetadata(ClassDefId(2118470673090911))
  b -> abc::KeyClassMetadata(ClassDefId(2118470673090911))
  b -> abc::KeyClassMro(ClassDefId(2697262749558013))
a -> b::KeyClassMetadata(ClassDefId(2846146646163701))
a -> b::KeyAbstractClassCheck(ClassDefId(2846146646163701))
  b -> abc::KeyAbstractClassCheck(ClassDefId(2697262749558013))
a -> b::KeyClassSynthesizedFields(ClassDefId(2846146646163701))
a -> b::KeyClassMro(ClassDefId(2846146646163701))
a -> abc::KeyClassSynthesizedFields(ClassDefId(2697262749558013))
a -> abc::KeyClassSynthesizedFields(ClassDefId(2118470673090911))
a -> abc::KeyClassMro(ClassDefId(2118470673090911))
```
