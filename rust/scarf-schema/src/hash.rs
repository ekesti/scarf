use crate::{PROTOCOL_VERSION, Schema, VariantKind};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

struct Hasher(u64);

impl Hasher {
    fn new() -> Self {
        Self(FNV_OFFSET)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    fn write_str(&mut self, s: &str) {
        self.write_bytes(&(s.len() as u32).to_le_bytes());
        self.write_bytes(s.as_bytes());
    }

    fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn finish(self) -> u64 {
        self.0
    }
}

pub fn schema_hash(schema: &Schema) -> u64 {
    let mut h = Hasher::new();
    h.write_str("scarf");
    h.write_u32(PROTOCOL_VERSION);
    h.write_str(&schema.module_name);

    h.write_str("pods");
    h.write_u32(schema.pods.len() as u32);
    for p in &schema.pods {
        h.write_str(&p.name);
        h.write_u32(p.fields.len() as u32);
        for f in &p.fields {
            h.write_str(&f.name);
            h.write_str(&f.ty.canonical_name());
        }
    }

    h.write_str("records");
    h.write_u32(schema.records.len() as u32);
    for r in &schema.records {
        h.write_str(&r.name);
        h.write_u32(r.fields.len() as u32);
        for f in &r.fields {
            h.write_str(&f.name);
            h.write_str(&f.ty.canonical_name());
        }
    }

    h.write_str("enums");
    h.write_u32(schema.enums.len() as u32);
    for e in &schema.enums {
        h.write_str(&e.name);
        h.write_u32(e.variants.len() as u32);
        for v in &e.variants {
            h.write_str(&v.name);
            match &v.kind {
                VariantKind::Unit => h.write_u32(0),
                VariantKind::Tuple(ty) => {
                    h.write_u32(1);
                    h.write_str(&ty.canonical_name());
                }
                VariantKind::Struct(fields) => {
                    h.write_u32(2);
                    h.write_u32(fields.len() as u32);
                    for f in fields {
                        h.write_str(&f.name);
                        h.write_str(&f.ty.canonical_name());
                    }
                }
            }
        }
    }

    h.write_str("callbacks");
    h.write_u32(schema.callbacks.len() as u32);
    for c in &schema.callbacks {
        h.write_str(&c.name);
        h.write_u32(c.methods.len() as u32);
        for m in &c.methods {
            h.write_str(&m.name);
            h.write_u32(m.params.len() as u32);
            for p in &m.params {
                h.write_str(&p.name);
                h.write_str(&p.ty.canonical_name());
            }
            h.write_str(&m.ret.canonical_name());
        }
    }

    h.write_str("objects");
    h.write_u32(schema.objects.len() as u32);
    for o in &schema.objects {
        h.write_str(&o.name);
        h.write_u32(o.methods.len() as u32);
        for m in &o.methods {
            hash_func(&mut h, schema, m);
        }
    }

    h.write_str("functions");
    h.write_u32(schema.functions.len() as u32);
    for f in &schema.functions {
        hash_func(&mut h, schema, f);
    }

    h.finish()
}

fn hash_func(h: &mut Hasher, schema: &Schema, f: &crate::FuncDef) {
    h.write_str(&schema.func_symbol(f));
    h.write_u32(u32::from(f.has_self));
    h.write_u32(u32::from(f.is_async));
    h.write_u32(f.params.len() as u32);
    for p in &f.params {
        h.write_str(&p.name);
        h.write_str(&p.ty.canonical_name());
    }
    h.write_str(&f.ret.canonical_name());
}
