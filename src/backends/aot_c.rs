use std::collections::HashMap;
use std::fmt::Write as FmtWrite;

use crate::ast::{BinaryOp, UnaryOp};
use crate::nir::{
    BlockId, NirCollectionKind, NirConst, NirFunction, NirModule, NirOp, NirParallelOp, Terminator,
    ValueId,
};

const C_RUNTIME_HEADER: &str = r#"#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <stdbool.h>
#include <string.h>
#include <math.h>
#include <setjmp.h>

typedef enum {
    NV_IG,
    NV_F,
    NV_B,
    NV_S,
    NV_NULL,
    NV_LIST,
    NV_TUPLE,
    NV_FN,
    NV_CLASS,
    NV_OBJ,
    NV_BOUND_METHOD,
    NV_ERROR,
    NV_WEAK,
    NV_PTR,
    NV_BUFFER,
    NV_ARENA,
    NV_VOID
} NovaKind;

typedef struct NovaVal NovaVal;
typedef struct NovaSeq NovaSeq;
typedef struct NovaClass NovaClass;
typedef struct NovaObj NovaObj;
typedef struct NovaBoundMethod NovaBoundMethod;
typedef struct NovaError NovaError;
typedef NovaVal (*NovaFnPtr)(int argc, NovaVal* argv);

struct NovaSeq {
    size_t len;
    size_t cap;
    NovaVal* items;
};

struct NovaVal {
    NovaKind kind;
    union {
        int64_t ig;
        double f;
        bool b;
        const char* s;
        NovaSeq* seq;
        NovaFnPtr fn;
        NovaClass* cls;
        NovaObj* obj;
        NovaBoundMethod* bound;
        NovaError* err;
    } as;
};

typedef struct {
    const char* name;
    NovaVal val;
} NovaField;

typedef struct {
    const char* name;
    NovaFnPtr fn;
    bool is_static;
    bool is_classmethod;
} NovaMethod;

typedef struct {
    const char* name;
    NovaFnPtr getter;
    NovaFnPtr setter;
} NovaProp;

struct NovaClass {
    const char* name;
    NovaClass* parent;
    const char** hierarchy;
    size_t hierarchy_len;
    bool is_abstract;
    bool is_frozen;
    const char* base_error_kind;
    NovaMethod* methods;
    size_t methods_len;
    NovaProp* props;
    size_t props_len;
    NovaField* class_attrs;
    size_t class_attrs_len;
    size_t class_attrs_cap;
};

struct NovaObj {
    NovaClass* cls;
    bool initialized;
    bool dropped;
    NovaField* fields;
    size_t fields_len;
    size_t fields_cap;
};

struct NovaBoundMethod {
    bool has_recv;
    NovaVal recv;
    NovaMethod method;
};

struct NovaError {
    const char* kind;
    const char* msg;
    const char** hierarchy;
    size_t hierarchy_len;
    NovaField* fields;
    size_t fields_len;
};

typedef struct {
    jmp_buf env;
    const char* kind;
    const char* msg;
} NovaTryFrame;

static NovaTryFrame nv_try_stack[64];
static int nv_try_top = -1;
static const char* nv_last_err_kind = "RuntimeError";
static const char* nv_last_err_msg = "";
static NovaVal nv_last_err_val = { NV_NULL, { 0 } };

static NovaVal nv_ig(int64_t v) { NovaVal r; r.kind = NV_IG; r.as.ig = v; return r; }
static NovaVal nv_f(double v) { NovaVal r; r.kind = NV_F; r.as.f = v; return r; }
static NovaVal nv_b(bool v) { NovaVal r; r.kind = NV_B; r.as.b = v; return r; }
static NovaVal nv_s(const char* v) { NovaVal r; r.kind = NV_S; r.as.s = v; return r; }
static NovaVal nv_null(void) { NovaVal r; r.kind = NV_NULL; r.as.ig = 0; return r; }
static NovaVal nv_void(void) { NovaVal r; r.kind = NV_VOID; r.as.ig = 0; return r; }
static NovaVal nv_fn_val(NovaFnPtr f) { NovaVal r; r.kind = NV_FN; r.as.fn = f; return r; }
static NovaVal nv_class_val(NovaClass* c) { NovaVal r; r.kind = NV_CLASS; r.as.cls = c; return r; }

static char* nv_cstr_dup(const char* s) {
    size_t n = strlen(s);
    char* p = (char*)malloc(n + 1);
    memcpy(p, s, n + 1);
    return p;
}

static NovaVal nv_make_err_val(const char* kind, const char* msg, const char** hier, size_t hier_len, NovaField* fields, size_t fields_len) {
    NovaError* e = (NovaError*)malloc(sizeof(NovaError));
    e->kind = kind;
    e->msg = msg;
    e->hierarchy = hier;
    e->hierarchy_len = hier_len;
    e->fields = fields;
    e->fields_len = fields_len;
    NovaVal r; r.kind = NV_ERROR; r.as.err = e; return r;
}

static void nv_throw(const char* kind, const char* msg) {
    nv_last_err_kind = kind;
    nv_last_err_msg = msg;
    nv_last_err_val = nv_make_err_val(kind, msg, NULL, 0, NULL, 0);
    if (nv_try_top >= 0) {
        longjmp(nv_try_stack[nv_try_top].env, 1);
    }
    fprintf(stderr, "%s: %s\n", kind, msg);
    exit(1);
}

static NovaVal nv_make_seq(NovaKind kind, size_t count, NovaVal* elems) {
    NovaSeq* seq = (NovaSeq*)malloc(sizeof(NovaSeq));
    seq->len = count;
    seq->cap = count > 4 ? count : 4;
    seq->items = (NovaVal*)malloc(sizeof(NovaVal) * seq->cap);
    for (size_t i = 0; i < count; i++) seq->items[i] = elems[i];
    NovaVal r; r.kind = kind; r.as.seq = seq; return r;
}

static double nv_as_double(NovaVal v) {
    if (v.kind == NV_IG) return (double)v.as.ig;
    if (v.kind == NV_F) return v.as.f;
    nv_throw("TypeError", "expected numeric operand");
    return 0.0;
}

static int64_t nv_as_ig(NovaVal v) {
    if (v.kind == NV_IG) return v.as.ig;
    nv_throw("TypeError", "expected integer 'ig'");
    return 0;
}

static NovaMethod* nv_find_method(NovaClass* cls, const char* name);

static bool nv_as_bool(NovaVal v) {
    if (v.kind == NV_B) return v.as.b;
    if (v.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(v.as.obj->cls, "bool");
        if (m) {
            NovaVal r = m->fn(1, &v);
            if (r.kind == NV_B) return r.as.b;
        }
        return true;
    }
    nv_throw("TypeError", "expected boolean 'b'");
    return false;
}

static NovaMethod* nv_find_method(NovaClass* cls, const char* name) {
    if (!cls) return NULL;
    for (size_t i = 0; i < cls->methods_len; i++) {
        if (strcmp(cls->methods[i].name, name) == 0) return &cls->methods[i];
    }
    return NULL;
}

static NovaProp* nv_find_prop(NovaClass* cls, const char* name) {
    if (!cls) return NULL;
    for (size_t i = 0; i < cls->props_len; i++) {
        if (strcmp(cls->props[i].name, name) == 0) return &cls->props[i];
    }
    return NULL;
}

static const char* nv_to_cstr(NovaVal v) {
    if (v.kind == NV_S) return v.as.s;
    if (v.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(v.as.obj->cls, "str");
        if (m) {
            NovaVal sv = m->fn(1, &v);
            if (sv.kind == NV_S) return sv.as.s;
        }
        char* buf = (char*)malloc(128);
        snprintf(buf, 128, "<%s instance>", v.as.obj->cls->name);
        return buf;
    }
    if (v.kind == NV_ERROR) {
        size_t n = strlen(v.as.err->kind) + strlen(v.as.err->msg) + 4;
        char* buf = (char*)malloc(n);
        snprintf(buf, n, "%s: %s", v.as.err->kind, v.as.err->msg);
        return buf;
    }
    if (v.kind == NV_CLASS) {
        size_t n = strlen(v.as.cls->name) + 12;
        char* buf = (char*)malloc(n);
        snprintf(buf, n, "<class %s>", v.as.cls->name);
        return buf;
    }
    char* buf = (char*)malloc(64);
    if (v.kind == NV_IG) snprintf(buf, 64, "%lld", (long long)v.as.ig);
    else if (v.kind == NV_F) {
        if (isfinite(v.as.f) && floor(v.as.f) == v.as.f) snprintf(buf, 64, "%.1f", v.as.f);
        else snprintf(buf, 64, "%.15g", v.as.f);
    }
    else if (v.kind == NV_B) snprintf(buf, 64, "%s", v.as.b ? "true" : "false");
    else if (v.kind == NV_NULL) snprintf(buf, 64, "null");
    else snprintf(buf, 64, "<val>");
    return buf;
}

static void nv_print_val(NovaVal v, bool repr) {
    switch (v.kind) {
        case NV_IG: printf("%lld", (long long)v.as.ig); break;
        case NV_F: {
            if (isfinite(v.as.f) && floor(v.as.f) == v.as.f) {
                printf("%.1f", v.as.f);
            } else {
                printf("%.15g", v.as.f);
            }
            break;
        }
        case NV_B: printf("%s", v.as.b ? "true" : "false"); break;
        case NV_S:
            if (repr) printf("\"%s\"", v.as.s);
            else printf("%s", v.as.s);
            break;
        case NV_NULL: printf("null"); break;
        case NV_LIST: {
            printf("[");
            for (size_t i = 0; i < v.as.seq->len; i++) {
                if (i > 0) printf(", ");
                nv_print_val(v.as.seq->items[i], true);
            }
            printf("]");
            break;
        }
        case NV_TUPLE: {
            printf("(");
            for (size_t i = 0; i < v.as.seq->len; i++) {
                if (i > 0) printf(", ");
                nv_print_val(v.as.seq->items[i], true);
            }
            if (v.as.seq->len == 1) printf(",");
            printf(")");
            break;
        }
        case NV_OBJ: {
            NovaMethod* m = nv_find_method(v.as.obj->cls, repr ? "repr" : "str");
            if (!m && repr) m = nv_find_method(v.as.obj->cls, "str");
            if (m) {
                NovaVal sv = m->fn(1, &v);
                printf("%s", nv_to_cstr(sv));
            } else {
                printf("<%s instance>", v.as.obj->cls->name);
            }
            break;
        }
        case NV_ERROR: printf("%s: %s", v.as.err->kind, v.as.err->msg); break;
        case NV_CLASS: printf("<class %s>", v.as.cls->name); break;
        case NV_BOUND_METHOD: printf("<bound method %s>", v.as.bound->method.name); break;
        case NV_WEAK: printf("<weak ref>"); break;
        case NV_PTR: printf("<ptr 0x%08llx>", (unsigned long long)v.as.ig); break;
        case NV_BUFFER: printf("<buffer #%lld>", (long long)v.as.ig); break;
        case NV_ARENA: printf("<arena #%lld>", (long long)v.as.ig); break;
        case NV_VOID: printf("void"); break;
        case NV_FN: printf("<fn>"); break;
    }
}

static NovaVal nv_builtin_print(int argc, NovaVal* argv) {
    for (int i = 0; i < argc; i++) {
        if (i > 0) printf(" ");
        nv_print_val(argv[i], false);
    }
    printf("\n");
    return nv_void();
}

static bool nv_strict_eq(NovaVal a, NovaVal b) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, "eq");
        if (m) {
            NovaVal args[2] = { a, b };
            NovaVal r = m->fn(2, args);
            return r.kind == NV_B && r.as.b;
        }
        return b.kind == NV_OBJ && a.as.obj == b.as.obj;
    }
    if (a.kind == NV_NULL && b.kind == NV_NULL) return true;
    if (a.kind == NV_NULL || b.kind == NV_NULL) return false;
    if (a.kind == NV_IG && b.kind == NV_IG) return a.as.ig == b.as.ig;
    if (a.kind == NV_F && b.kind == NV_F) return a.as.f == b.as.f;
    if (a.kind == NV_IG && b.kind == NV_F) return (double)a.as.ig == b.as.f;
    if (a.kind == NV_F && b.kind == NV_IG) return a.as.f == (double)b.as.ig;
    if (a.kind == NV_B && b.kind == NV_B) return a.as.b == b.as.b;
    if (a.kind == NV_S && b.kind == NV_S) return strcmp(a.as.s, b.as.s) == 0;
    if (a.kind == NV_CLASS && b.kind == NV_CLASS) return a.as.cls == b.as.cls;
    return false;
}

static NovaVal nv_try_obj_binop(NovaVal a, NovaVal b, const char* fwd, const char* rev, bool* ok) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, fwd);
        if (m) {
            NovaVal args[2] = { a, b };
            *ok = true;
            return m->fn(2, args);
        }
    }
    if (b.kind == NV_OBJ && rev != NULL) {
        NovaMethod* m = nv_find_method(b.as.obj->cls, rev);
        if (m) {
            NovaVal args[2] = { b, a };
            *ok = true;
            return m->fn(2, args);
        }
    }
    *ok = false;
    return nv_null();
}

static bool nv_cmp_lt(NovaVal a, NovaVal b) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, "lt");
        if (m) {
            NovaVal args[2] = { a, b };
            return nv_as_bool(m->fn(2, args));
        }
    }
    if (a.kind == NV_S && b.kind == NV_S) return strcmp(a.as.s, b.as.s) < 0;
    return nv_as_double(a) < nv_as_double(b);
}

static bool nv_cmp_gt(NovaVal a, NovaVal b) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, "gt");
        if (m) {
            NovaVal args[2] = { a, b };
            return nv_as_bool(m->fn(2, args));
        }
    }
    if (a.kind == NV_S && b.kind == NV_S) return strcmp(a.as.s, b.as.s) > 0;
    return nv_as_double(a) > nv_as_double(b);
}

static bool nv_cmp_le(NovaVal a, NovaVal b) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, "le");
        if (m) {
            NovaVal args[2] = { a, b };
            return nv_as_bool(m->fn(2, args));
        }
    }
    if (a.kind == NV_S && b.kind == NV_S) return strcmp(a.as.s, b.as.s) <= 0;
    return nv_as_double(a) <= nv_as_double(b);
}

static bool nv_cmp_ge(NovaVal a, NovaVal b) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, "ge");
        if (m) {
            NovaVal args[2] = { a, b };
            return nv_as_bool(m->fn(2, args));
        }
    }
    if (a.kind == NV_S && b.kind == NV_S) return strcmp(a.as.s, b.as.s) >= 0;
    return nv_as_double(a) >= nv_as_double(b);
}

static NovaVal nv_add(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "add", "radd", &handled);
    if (handled) return ov;
    if (a.kind == NV_IG && b.kind == NV_IG) {
        if ((b.as.ig > 0 && a.as.ig > INT64_MAX - b.as.ig) ||
            (b.as.ig < 0 && a.as.ig < INT64_MIN - b.as.ig)) {
            nv_throw("OverflowError", "integer overflow in addition");
        }
        return nv_ig(a.as.ig + b.as.ig);
    }
    if (a.kind == NV_S && b.kind == NV_S) {
        size_t la = strlen(a.as.s), lb = strlen(b.as.s);
        char* buf = (char*)malloc(la + lb + 1);
        memcpy(buf, a.as.s, la);
        memcpy(buf + la, b.as.s, lb + 1);
        return nv_s(buf);
    }
    return nv_f(nv_as_double(a) + nv_as_double(b));
}

static NovaVal nv_sub(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "sub", "rsub", &handled);
    if (handled) return ov;
    if (a.kind == NV_IG && b.kind == NV_IG) {
        if ((b.as.ig < 0 && a.as.ig > INT64_MAX + b.as.ig) ||
            (b.as.ig > 0 && a.as.ig < INT64_MIN + b.as.ig)) {
            nv_throw("OverflowError", "integer overflow in subtraction");
        }
        return nv_ig(a.as.ig - b.as.ig);
    }
    return nv_f(nv_as_double(a) - nv_as_double(b));
}

static NovaVal nv_mul(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "mul", "rmul", &handled);
    if (handled) return ov;
    if (a.kind == NV_IG && b.kind == NV_IG) {
        int64_t x = a.as.ig, y = b.as.ig;
        if (x > 0 && y > 0 && x > INT64_MAX / y) nv_throw("OverflowError", "integer overflow in multiplication");
        if (x > 0 && y < 0 && y < INT64_MIN / x) nv_throw("OverflowError", "integer overflow in multiplication");
        if (x < 0 && y > 0 && x < INT64_MIN / y) nv_throw("OverflowError", "integer overflow in multiplication");
        if (x < 0 && y < 0 && x < INT64_MAX / y) nv_throw("OverflowError", "integer overflow in multiplication");
        return nv_ig(x * y);
    }
    return nv_f(nv_as_double(a) * nv_as_double(b));
}

static NovaVal nv_div(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "div", "rdiv", &handled);
    if (handled) return ov;
    double lhs = nv_as_double(a), rhs = nv_as_double(b);
    if (rhs == 0.0) nv_throw("DivisionError", "division by zero");
    return nv_f(lhs / rhs);
}

static int64_t nv_floor_div_i64(int64_t a, int64_t b) {
    if (b == 0) nv_throw("DivisionError", "division by zero");
    if (a == INT64_MIN && b == -1) nv_throw("OverflowError", "integer overflow in floor division");
    int64_t q = a / b;
    int64_t r = a % b;
    if (r != 0 && ((r < 0) != (b < 0))) q -= 1;
    return q;
}

static NovaVal nv_floordiv(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "floordiv", "rfloordiv", &handled);
    if (handled) return ov;
    if (a.kind == NV_IG && b.kind == NV_IG) {
        return nv_ig(nv_floor_div_i64(a.as.ig, b.as.ig));
    }
    double lhs = nv_as_double(a), rhs = nv_as_double(b);
    if (rhs == 0.0) nv_throw("DivisionError", "division by zero");
    return nv_f(floor(lhs / rhs));
}

static NovaVal nv_mod(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "mod", "rmod", &handled);
    if (handled) return ov;
    if (a.kind == NV_IG && b.kind == NV_IG) {
        int64_t q = nv_floor_div_i64(a.as.ig, b.as.ig);
        return nv_ig(a.as.ig - q * b.as.ig);
    }
    double lhs = nv_as_double(a), rhs = nv_as_double(b);
    if (rhs == 0.0) nv_throw("DivisionError", "division by zero");
    double q = floor(lhs / rhs);
    return nv_f(lhs - q * rhs);
}

static NovaVal nv_pow(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "pow", "rpow", &handled);
    if (handled) return ov;
    if (a.kind == NV_IG && b.kind == NV_IG && b.as.ig >= 0) {
        int64_t res = 1;
        for (int64_t i = 0; i < b.as.ig; i++) {
            res = nv_mul(nv_ig(res), a).as.ig;
        }
        return nv_ig(res);
    }
    return nv_f(pow(nv_as_double(a), nv_as_double(b)));
}

static NovaVal nv_neg(NovaVal a) {
    if (a.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(a.as.obj->cls, "neg");
        if (m) return m->fn(1, &a);
    }
    if (a.kind == NV_IG) return nv_sub(nv_ig(0), a);
    return nv_f(-nv_as_double(a));
}

static NovaVal nv_bitor(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "bitor", NULL, &handled);
    if (handled) return ov;
    return nv_ig(nv_as_ig(a) | nv_as_ig(b));
}

static NovaVal nv_bitand(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "bitand", NULL, &handled);
    if (handled) return ov;
    return nv_ig(nv_as_ig(a) & nv_as_ig(b));
}

static NovaVal nv_bitxor(NovaVal a, NovaVal b) {
    bool handled = false;
    NovaVal ov = nv_try_obj_binop(a, b, "bitxor", NULL, &handled);
    if (handled) return ov;
    return nv_ig(nv_as_ig(a) ^ nv_as_ig(b));
}

static bool nv_in(NovaVal needle, NovaVal hay) {
    if (hay.kind == NV_LIST || hay.kind == NV_TUPLE) {
        for (size_t i = 0; i < hay.as.seq->len; i++) {
            if (nv_strict_eq(needle, hay.as.seq->items[i])) return true;
        }
        return false;
    }
    if (hay.kind == NV_S && needle.kind == NV_S) {
        return strstr(hay.as.s, needle.as.s) != NULL;
    }
    nv_throw("TypeError", "'in' unsupported for type");
    return false;
}

static NovaVal nv_index(NovaVal t, NovaVal idx) {
    if (t.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(t.as.obj->cls, "getitem");
        if (m) {
            NovaVal args[2] = { t, idx };
            return m->fn(2, args);
        }
    }
    if (t.kind == NV_LIST || t.kind == NV_TUPLE) {
        int64_t i = nv_as_ig(idx);
        int64_t len = (int64_t)t.as.seq->len;
        if (i < 0) i += len;
        if (i < 0 || i >= len) nv_throw("IndexError", "index out of range");
        return t.as.seq->items[i];
    }
    nv_throw("TypeError", "cannot index value");
    return nv_null();
}

static void nv_index_set(NovaVal t, NovaVal idx, NovaVal val) {
    if (t.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(t.as.obj->cls, "setitem");
        if (m) {
            NovaVal args[3] = { t, idx, val };
            m->fn(3, args);
            return;
        }
    }
    if (t.kind == NV_LIST) {
        int64_t i = nv_as_ig(idx);
        int64_t len = (int64_t)t.as.seq->len;
        if (i < 0) i += len;
        if (i < 0 || i >= len) nv_throw("IndexError", "index out of range");
        t.as.seq->items[i] = val;
        return;
    }
    nv_throw("TypeError", "cannot assign by index");
}

static NovaVal nv_slice(NovaVal t, bool has_start, NovaVal start_v, bool has_stop, NovaVal stop_v, bool has_step, NovaVal step_v) {
    if (t.kind == NV_LIST || t.kind == NV_TUPLE) {
        int64_t len = (int64_t)t.as.seq->len;
        int64_t step = has_step ? nv_as_ig(step_v) : 1;
        if (step == 0) nv_throw("ValueError", "slice step cannot be zero");
        int64_t start = has_start ? nv_as_ig(start_v) : (step > 0 ? 0 : len - 1);
        int64_t stop = has_stop ? nv_as_ig(stop_v) : (step > 0 ? len : -1);
        if (start < 0) start += len;
        if (stop < 0 && has_stop) stop += len;
        if (step > 0) {
            if (start < 0) start = 0;
            if (start > len) start = len;
            if (stop < 0) stop = 0;
            if (stop > len) stop = len;
        } else {
            if (start >= len) start = len - 1;
            if (stop >= len) stop = len - 1;
        }
        size_t cap = (size_t)len;
        NovaVal* items = cap > 0 ? (NovaVal*)malloc(sizeof(NovaVal) * cap) : NULL;
        size_t out_len = 0;
        if (step > 0) {
            for (int64_t i = start; i < stop; i += step) items[out_len++] = t.as.seq->items[i];
        } else {
            for (int64_t i = start; i > stop; i += step) {
                if (i >= 0 && i < len) items[out_len++] = t.as.seq->items[i];
            }
        }
        NovaVal res = nv_make_seq(t.kind, out_len, items);
        if (items) free(items);
        return res;
    }
    nv_throw("TypeError", "cannot slice value");
    return nv_null();
}

static NovaVal nv_parallel_sum(NovaVal seq) {
    if (seq.kind != NV_LIST && seq.kind != NV_TUPLE) nv_throw("TypeError", "parallel.sum() requires a collection");
    if (seq.as.seq->len == 0) return nv_ig(0);
    NovaVal acc = seq.as.seq->items[0];
    for (size_t i = 1; i < seq.as.seq->len; i++) {
        acc = nv_add(acc, seq.as.seq->items[i]);
    }
    return acc;
}

static NovaVal nv_parallel_minmax(NovaVal seq, bool is_max) {
    if (seq.kind != NV_LIST && seq.kind != NV_TUPLE) nv_throw("TypeError", "parallel min/max requires a collection");
    if (seq.as.seq->len == 0) nv_throw("EmptyCollectionError", "empty collection");
    NovaVal best = seq.as.seq->items[0];
    for (size_t i = 1; i < seq.as.seq->len; i++) {
        double cur = nv_as_double(seq.as.seq->items[i]);
        double bst = nv_as_double(best);
        if ((is_max && cur > bst) || (!is_max && cur < bst)) best = seq.as.seq->items[i];
    }
    return best;
}

static NovaVal nv_parallel_count(NovaVal seq, NovaVal fn_val) {
    if (seq.kind != NV_LIST && seq.kind != NV_TUPLE) nv_throw("TypeError", "parallel.count() requires a collection");
    if (fn_val.kind != NV_FN) nv_throw("TypeError", "parallel.count() requires a function");
    int64_t count = 0;
    for (size_t i = 0; i < seq.as.seq->len; i++) {
        NovaVal arg = seq.as.seq->items[i];
        if (nv_as_bool(fn_val.as.fn(1, &arg))) count++;
    }
    return nv_ig(count);
}

static NovaVal nv_builtin_len(NovaVal v) {
    if (v.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(v.as.obj->cls, "len");
        if (m) return m->fn(1, &v);
    }
    if (v.kind == NV_LIST || v.kind == NV_TUPLE) return nv_ig((int64_t)v.as.seq->len);
    if (v.kind == NV_S) return nv_ig((int64_t)strlen(v.as.s));
    nv_throw("TypeError", "len() unsupported type");
    return nv_ig(0);
}

static NovaVal nv_cast_ig(NovaVal v) {
    if (v.kind == NV_IG) return v;
    if (v.kind == NV_F) return nv_ig((int64_t)v.as.f);
    if (v.kind == NV_B) return nv_ig(v.as.b ? 1 : 0);
    if (v.kind == NV_S) {
        char* end = NULL;
        long long res = strtoll(v.as.s, &end, 10);
        if (end == v.as.s || *end != '\0') nv_throw("ValueError", "cannot convert string to ig");
        return nv_ig((int64_t)res);
    }
    nv_throw("TypeError", "cannot convert value to ig");
    return nv_ig(0);
}

static NovaVal nv_cast_f(NovaVal v) {
    if (v.kind == NV_IG) return nv_f((double)v.as.ig);
    if (v.kind == NV_F) return v;
    if (v.kind == NV_S) {
        char* end = NULL;
        double res = strtod(v.as.s, &end);
        if (end == v.as.s || *end != '\0') nv_throw("ValueError", "cannot convert string to f");
        return nv_f(res);
    }
    nv_throw("TypeError", "cannot convert value to f");
    return nv_f(0.0);
}

static NovaVal nv_cast_b(NovaVal v) {
    if (v.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(v.as.obj->cls, "bool");
        if (m) return m->fn(1, &v);
        return nv_b(true);
    }
    if (v.kind == NV_B) return v;
    if (v.kind == NV_IG) return nv_b(v.as.ig != 0);
    if (v.kind == NV_F) return nv_b(v.as.f != 0.0);
    if (v.kind == NV_S) return nv_b(v.as.s[0] != '\0');
    if (v.kind == NV_NULL) return nv_b(false);
    if (v.kind == NV_LIST || v.kind == NV_TUPLE) return nv_b(v.as.seq->len > 0);
    nv_throw("TypeError", "cannot convert value to b");
    return nv_b(false);
}

static NovaVal nv_cast_s(NovaVal v) {
    return nv_s(nv_to_cstr(v));
}

static bool nv_field_get_arr(NovaField* fields, size_t len, const char* name, NovaVal* out) {
    for (size_t i = 0; i < len; i++) {
        if (strcmp(fields[i].name, name) == 0) { *out = fields[i].val; return true; }
    }
    return false;
}

static void nv_field_set_arr(NovaField** fields, size_t* len, size_t* cap, const char* name, NovaVal val) {
    for (size_t i = 0; i < *len; i++) {
        if (strcmp((*fields)[i].name, name) == 0) { (*fields)[i].val = val; return; }
    }
    if (*len >= *cap) {
        *cap = (*cap == 0) ? 8 : (*cap * 2);
        *fields = (NovaField*)realloc(*fields, sizeof(NovaField) * (*cap));
    }
    (*fields)[*len].name = nv_cstr_dup(name);
    (*fields)[*len].val = val;
    (*len)++;
}

static NovaVal nv_call_method_entry(NovaMethod* m, bool has_cls, NovaClass* cls, bool has_obj, NovaVal obj, int argc, NovaVal* argv) {
    if (m->is_static) return m->fn(argc, argv);
    if (m->is_classmethod && has_cls) {
        NovaVal* full = (NovaVal*)malloc(sizeof(NovaVal) * (size_t)(argc + 1));
        full[0] = nv_class_val(cls);
        for (int i = 0; i < argc; i++) full[i + 1] = argv[i];
        NovaVal r = m->fn(argc + 1, full);
        free(full);
        return r;
    }
    if (has_obj) {
        NovaVal* full = (NovaVal*)malloc(sizeof(NovaVal) * (size_t)(argc + 1));
        full[0] = obj;
        for (int i = 0; i < argc; i++) full[i + 1] = argv[i];
        NovaVal r = m->fn(argc + 1, full);
        free(full);
        return r;
    }
    return m->fn(argc, argv);
}

static NovaVal nv_new_instance(NovaClass* cls, int argc, NovaVal* argv) {
    if (cls->is_abstract) nv_throw("TypeError", "cannot instantiate abstract class");
    NovaObj* obj = (NovaObj*)malloc(sizeof(NovaObj));
    obj->cls = cls;
    obj->initialized = false;
    obj->dropped = false;
    obj->fields = NULL;
    obj->fields_len = 0;
    obj->fields_cap = 0;
    NovaVal ov; ov.kind = NV_OBJ; ov.as.obj = obj;
    NovaMethod* init_m = nv_find_method(cls, "init");
    if (init_m) {
        nv_call_method_entry(init_m, true, cls, true, ov, argc, argv);
    } else if (cls->base_error_kind != NULL) {
        const char* msg = (argc > 0) ? nv_to_cstr(argv[0]) : cls->name;
        nv_field_set_arr(&obj->fields, &obj->fields_len, &obj->fields_cap, "message", nv_s(msg));
    } else if (argc > 0) {
        nv_throw("TypeError", "constructor takes no arguments");
    }
    obj->initialized = true;
    return ov;
}

static NovaVal nv_make_bound(bool has_recv, NovaVal recv, NovaMethod m) {
    NovaBoundMethod* b = (NovaBoundMethod*)malloc(sizeof(NovaBoundMethod));
    b->has_recv = has_recv;
    b->recv = recv;
    b->method = m;
    NovaVal r; r.kind = NV_BOUND_METHOD; r.as.bound = b; return r;
}

static NovaVal nv_get_field(NovaVal target, const char* field) {
    if (target.kind == NV_OBJ) {
        NovaObj* obj = target.as.obj;
        if (obj->dropped) nv_throw("MemoryError", "use-after-free on dropped instance");
        NovaVal out;
        if (nv_field_get_arr(obj->fields, obj->fields_len, field, &out)) return out;
        NovaProp* prop = nv_find_prop(obj->cls, field);
        if (prop && prop->getter) return prop->getter(1, &target);
        for (NovaClass* c = obj->cls; c != NULL; c = c->parent) {
            if (nv_field_get_arr(c->class_attrs, c->class_attrs_len, field, &out)) return out;
        }
        NovaMethod* m = nv_find_method(obj->cls, field);
        if (m) return nv_make_bound(!m->is_static, m->is_classmethod ? nv_class_val(obj->cls) : target, *m);
        nv_throw("NameError", "instance has no such field");
    }
    if (target.kind == NV_CLASS) {
        NovaVal out;
        for (NovaClass* c = target.as.cls; c != NULL; c = c->parent) {
            if (nv_field_get_arr(c->class_attrs, c->class_attrs_len, field, &out)) return out;
        }
        NovaMethod* m = nv_find_method(target.as.cls, field);
        if (m) return nv_make_bound(m->is_classmethod, target, *m);
        nv_throw("NameError", "class has no such attribute");
    }
    if (target.kind == NV_ERROR) {
        if (strcmp(field, "message") == 0) return nv_s(target.as.err->msg);
        if (strcmp(field, "type") == 0) return nv_s(target.as.err->kind);
        if (strcmp(field, "cause") == 0) return nv_null();
        NovaVal out;
        if (nv_field_get_arr(target.as.err->fields, target.as.err->fields_len, field, &out)) return out;
        nv_throw("NameError", "error has no such field");
    }
    nv_throw("TypeError", "cannot access field on value");
    return nv_null();
}

static NovaVal nv_set_field(NovaVal target, const char* field, NovaVal val) {
    if (target.kind == NV_OBJ) {
        NovaObj* obj = target.as.obj;
        if (obj->dropped) nv_throw("MemoryError", "use-after-free on dropped instance");
        if (obj->cls->is_frozen && obj->initialized) {
            nv_throw("TypeError", "cannot modify frozen instance field");
        }
        NovaProp* prop = nv_find_prop(obj->cls, field);
        if (prop) {
            if (prop->setter) {
                NovaVal args[2] = { target, val };
                prop->setter(2, args);
                return val;
            }
            if (prop->getter) nv_throw("TypeError", "property has no setter");
        }
        nv_field_set_arr(&obj->fields, &obj->fields_len, &obj->fields_cap, field, val);
        return val;
    }
    if (target.kind == NV_CLASS) {
        NovaClass* cls = target.as.cls;
        nv_field_set_arr(&cls->class_attrs, &cls->class_attrs_len, &cls->class_attrs_cap, field, val);
        return val;
    }
    nv_throw("TypeError", "cannot set field on value");
    return val;
}

static NovaVal nv_mem_method(NovaVal target, const char* method, int argc, NovaVal* argv);

static NovaVal nv_method_call(NovaVal target, const char* method, int argc, NovaVal* argv) {
    if (target.kind == NV_WEAK || target.kind == NV_ARENA || target.kind == NV_BUFFER || target.kind == NV_PTR) {
        return nv_mem_method(target, method, argc, argv);
    }
    if (target.kind == NV_OBJ) {
        if (target.as.obj->dropped) nv_throw("MemoryError", "use-after-free on dropped instance");
        NovaMethod* m = nv_find_method(target.as.obj->cls, method);
        if (m) return nv_call_method_entry(m, true, target.as.obj->cls, true, target, argc, argv);
        nv_throw("NameError", "instance has no such method");
    }
    if (target.kind == NV_CLASS) {
        NovaMethod* m = nv_find_method(target.as.cls, method);
        if (m) return nv_call_method_entry(m, true, target.as.cls, false, nv_null(), argc, argv);
        nv_throw("NameError", "class has no such method");
    }
    if (target.kind == NV_LIST) {
        NovaSeq* seq = target.as.seq;
        if (strcmp(method, "append") == 0 && argc == 1) {
            if (seq->len >= seq->cap) {
                seq->cap = seq->cap == 0 ? 4 : seq->cap * 2;
                seq->items = (NovaVal*)realloc(seq->items, sizeof(NovaVal) * seq->cap);
            }
            seq->items[seq->len++] = argv[0];
            return nv_void();
        }
        if (strcmp(method, "pop") == 0 && seq->len > 0) {
            return seq->items[--seq->len];
        }
    }
    nv_throw("NameError", "unsupported method call");
    return nv_null();
}

static NovaVal nv_super_call(NovaClass* cls, NovaVal recv, const char* method, int argc, NovaVal* argv) {
    if (cls && cls->parent) {
        NovaMethod* m = nv_find_method(cls->parent, method);
        if (m) return nv_call_method_entry(m, true, cls->parent, true, recv, argc, argv);
    }
    if (cls && cls->base_error_kind != NULL && strcmp(method, "init") == 0) {
        if (argc > 0 && recv.kind == NV_OBJ) {
            NovaObj* obj = recv.as.obj;
            nv_field_set_arr(&obj->fields, &obj->fields_len, &obj->fields_cap, "message", nv_s(nv_to_cstr(argv[0])));
        }
        return recv;
    }
    nv_throw("NameError", "super method not found");
    return nv_null();
}

static NovaVal nv_call_val(NovaVal callee, int argc, NovaVal* argv) {
    if (callee.kind == NV_FN) return callee.as.fn(argc, argv);
    if (callee.kind == NV_CLASS) return nv_new_instance(callee.as.cls, argc, argv);
    if (callee.kind == NV_OBJ) {
        NovaMethod* m = nv_find_method(callee.as.obj->cls, "call");
        if (m) return nv_call_method_entry(m, true, callee.as.obj->cls, true, callee, argc, argv);
    }
    if (callee.kind == NV_BOUND_METHOD) {
        NovaBoundMethod* b = callee.as.bound;
        if (!b->has_recv) return b->method.fn(argc, argv);
        NovaVal* full = (NovaVal*)malloc(sizeof(NovaVal) * (size_t)(argc + 1));
        full[0] = b->recv;
        for (int i = 0; i < argc; i++) full[i + 1] = argv[i];
        NovaVal r = b->method.fn(argc + 1, full);
        free(full);
        return r;
    }
    nv_throw("TypeError", "value is not callable");
    return nv_null();
}

static void nv_throw_val(NovaVal v) {
    if (v.kind == NV_NULL) {
        if (nv_last_err_val.kind == NV_ERROR) {
            nv_last_err_kind = nv_last_err_val.as.err->kind;
            nv_last_err_msg = nv_last_err_val.as.err->msg;
            if (nv_try_top >= 0) longjmp(nv_try_stack[nv_try_top].env, 1);
            fprintf(stderr, "%s: %s\n", nv_last_err_kind, nv_last_err_msg);
            exit(1);
        }
        nv_throw("RuntimeError", "no active error to re-throw");
    }
    if (v.kind == NV_ERROR) {
        nv_last_err_val = v;
        nv_last_err_kind = v.as.err->kind;
        nv_last_err_msg = v.as.err->msg;
        if (nv_try_top >= 0) longjmp(nv_try_stack[nv_try_top].env, 1);
        fprintf(stderr, "%s: %s\n", nv_last_err_kind, nv_last_err_msg);
        exit(1);
    }
    if (v.kind == NV_OBJ && v.as.obj->cls->base_error_kind != NULL) {
        NovaObj* obj = v.as.obj;
        NovaVal mv;
        const char* msg = nv_field_get_arr(obj->fields, obj->fields_len, "message", &mv)
            ? nv_to_cstr(mv)
            : (nv_field_get_arr(obj->fields, obj->fields_len, "msg", &mv) ? nv_to_cstr(mv) : obj->cls->name);
        NovaField* copied = NULL;
        if (obj->fields_len > 0) {
            copied = (NovaField*)malloc(sizeof(NovaField) * obj->fields_len);
            for (size_t i = 0; i < obj->fields_len; i++) copied[i] = obj->fields[i];
        }
        NovaVal err = nv_make_err_val(obj->cls->name, msg, obj->cls->hierarchy, obj->cls->hierarchy_len, copied, obj->fields_len);
        nv_throw_val(err);
    }
    nv_throw("RuntimeError", nv_to_cstr(v));
}

static NovaVal nv_get_caught_error(void) {
    if (nv_last_err_val.kind == NV_ERROR) return nv_last_err_val;
    return nv_make_err_val(nv_last_err_kind, nv_last_err_msg, NULL, 0, NULL, 0);
}

static bool nv_err_kind_matches(const char* actual, const char* handler) {
    if (strcmp(handler, "Error") == 0) return true;
    if (strcmp(handler, "RuntimeError") == 0) {
        return strcmp(actual, "RuntimeError") == 0 || strcmp(actual, "DivisionError") == 0
            || strcmp(actual, "IndexError") == 0 || strcmp(actual, "KeyError") == 0
            || strcmp(actual, "NameError") == 0 || strcmp(actual, "OverflowError") == 0
            || strcmp(actual, "EmptyCollectionError") == 0 || strcmp(actual, "MemoryError") == 0
            || strcmp(actual, "CancelledError") == 0 || strcmp(actual, "TimeoutError") == 0;
    }
    return strcmp(actual, handler) == 0;
}

static NovaVal nv_err_matches(NovaVal err, const char* handler) {
    if (err.kind != NV_ERROR) return nv_b(false);
    NovaError* e = err.as.err;
    for (size_t i = 0; i < e->hierarchy_len; i++) {
        if (strcmp(e->hierarchy[i], handler) == 0) return nv_b(true);
    }
    return nv_b(nv_err_kind_matches(e->kind, handler));
}

static NovaVal nv_builtin_type(NovaVal v) {
    switch (v.kind) {
        case NV_IG: return nv_s("ig");
        case NV_F: return nv_s("f");
        case NV_B: return nv_s("b");
        case NV_S: return nv_s("s");
        case NV_NULL: return nv_s("null");
        case NV_LIST: return nv_s("list");
        case NV_TUPLE: return nv_s("tuple");
        case NV_FN: case NV_BOUND_METHOD: return nv_s("fn");
        case NV_CLASS: return nv_s("class");
        case NV_OBJ: return nv_s(v.as.obj->cls->name);
        case NV_ERROR: return nv_s(v.as.err->kind);
        case NV_WEAK: return nv_s("weak");
        case NV_PTR: return nv_s("ptr");
        case NV_BUFFER: return nv_s("buffer");
        case NV_ARENA: return nv_s("arena");
        case NV_VOID: return nv_s("void");
    }
    return nv_s("unknown");
}

static NovaVal nv_builtin_isinstance(NovaVal obj, NovaVal cls_or_name) {
    const char* target = cls_or_name.kind == NV_CLASS ? cls_or_name.as.cls->name : (cls_or_name.kind == NV_S ? cls_or_name.as.s : NULL);
    if (!target) return nv_b(false);
    if (obj.kind == NV_OBJ) {
        for (size_t i = 0; i < obj.as.obj->cls->hierarchy_len; i++) {
            if (strcmp(obj.as.obj->cls->hierarchy[i], target) == 0) return nv_b(true);
        }
        return nv_b(false);
    }
    if (obj.kind == NV_ERROR) return nv_err_matches(obj, target);
    return nv_b(strcmp(nv_builtin_type(obj).as.s, target) == 0);
}

static NovaVal nv_builtin_issubclass(NovaVal sub, NovaVal sup) {
    if (sub.kind != NV_CLASS || sup.kind != NV_CLASS) return nv_b(false);
    for (size_t i = 0; i < sub.as.cls->hierarchy_len; i++) {
        if (strcmp(sub.as.cls->hierarchy[i], sup.as.cls->name) == 0) return nv_b(true);
    }
    return nv_b(false);
}

static NovaVal nv_builtin_assert(int argc, NovaVal* argv) {
    bool ok = argc >= 1 && argv[0].kind == NV_B && argv[0].as.b;
    if (!ok) {
        const char* msg = (argc >= 2) ? nv_to_cstr(argv[1]) : "assertion failed";
        nv_throw("AssertionError", msg);
    }
    return nv_void();
}

static NovaVal nv_builtin_assert_eq(int argc, NovaVal* argv) {
    if (argc < 2 || !nv_strict_eq(argv[0], argv[1])) {
        nv_throw("AssertionError", "assert_eq failed");
    }
    return nv_void();
}

typedef struct {
    int64_t id;
    uint8_t* ptr;
    size_t len;
    bool freed;
    int64_t arena_id;
} NovaMemBlock;

static NovaMemBlock* nv_mem_blocks = NULL;
static size_t nv_mem_count = 0;
static size_t nv_mem_cap = 0;
static int64_t nv_mem_next_id = 1;
static int64_t nv_arena_next_id = 1;
static int64_t nv_arena_stack[64];
static int nv_arena_top = -1;

static NovaMemBlock* nv_find_block(int64_t id) {
    for (size_t i = 0; i < nv_mem_count; i++) {
        if (nv_mem_blocks[i].id == id) return &nv_mem_blocks[i];
    }
    nv_throw("MemoryError", "invalid memory handle");
    return NULL;
}

static NovaVal nv_arena_enter(void) {
    int64_t aid = nv_arena_next_id++;
    if (nv_arena_top < 63) nv_arena_stack[++nv_arena_top] = aid;
    NovaVal r; r.kind = NV_ARENA; r.as.ig = aid; return r;
}

static void nv_arena_exit(NovaVal aid_val) {
    int64_t aid = aid_val.as.ig;
    if (nv_arena_top >= 0 && nv_arena_stack[nv_arena_top] == aid) nv_arena_top--;
    for (size_t i = 0; i < nv_mem_count; i++) {
        if (nv_mem_blocks[i].arena_id == aid && !nv_mem_blocks[i].freed) {
            free(nv_mem_blocks[i].ptr);
            nv_mem_blocks[i].ptr = NULL;
            nv_mem_blocks[i].freed = true;
        }
    }
}

static bool nv_arena_is_active(int64_t aid) {
    for (int i = 0; i <= nv_arena_top; i++) {
        if (nv_arena_stack[i] == aid) return true;
    }
    return false;
}

static NovaVal nv_mem_alloc_kind(NovaKind kind, int64_t bytes, int64_t arena_override) {
    if (bytes < 0) nv_throw("MemoryError", "allocation size cannot be negative");
    if (arena_override > 0 && !nv_arena_is_active(arena_override)) {
        nv_throw("MemoryError", "use-after-free: arena is no longer active");
    }
    if (nv_mem_count >= nv_mem_cap) {
        nv_mem_cap = nv_mem_cap == 0 ? 16 : nv_mem_cap * 2;
        nv_mem_blocks = (NovaMemBlock*)realloc(nv_mem_blocks, sizeof(NovaMemBlock) * nv_mem_cap);
    }
    size_t sz = (size_t)bytes;
    uint8_t* p = (uint8_t*)calloc(sz > 0 ? sz : 1, 1);
    int64_t id = nv_mem_next_id++;
    int64_t aid = arena_override > 0 ? arena_override : (nv_arena_top >= 0 ? nv_arena_stack[nv_arena_top] : 0);
    nv_mem_blocks[nv_mem_count].id = id;
    nv_mem_blocks[nv_mem_count].ptr = p;
    nv_mem_blocks[nv_mem_count].len = sz;
    nv_mem_blocks[nv_mem_count].freed = false;
    nv_mem_blocks[nv_mem_count].arena_id = aid;
    nv_mem_count++;
    NovaVal r; r.kind = kind; r.as.ig = id; return r;
}

static void nv_mem_free_id(int64_t id) {
    NovaMemBlock* blk = nv_find_block(id);
    if (blk->freed) nv_throw("MemoryError", "double free detected");
    free(blk->ptr);
    blk->ptr = NULL;
    blk->freed = true;
}

static void nv_mem_check_bounds(NovaMemBlock* blk, int64_t off, size_t width) {
    if (blk->freed) nv_throw("MemoryError", "use-after-free on released memory");
    if (off < 0 || (size_t)off + width > blk->len) nv_throw("MemoryError", "out-of-bounds memory access");
}

static NovaVal nv_make_weak(NovaVal target) {
    if (target.kind != NV_OBJ) nv_throw("TypeError", "weak() expects object instance in AOT");
    NovaVal r; r.kind = NV_WEAK; r.as.obj = target.as.obj; return r;
}

static NovaVal nv_drop_val(NovaVal target) {
    if (target.kind == NV_PTR || target.kind == NV_BUFFER) {
        nv_mem_free_id(target.as.ig);
        return nv_void();
    }
    if (target.kind == NV_OBJ) {
        NovaObj* obj = target.as.obj;
        if (obj->dropped) nv_throw("MemoryError", "double drop on instance");
        obj->dropped = true;
        free(obj->fields);
        obj->fields = NULL;
        obj->fields_len = 0;
        obj->fields_cap = 0;
        return nv_void();
    }
    if (target.kind == NV_LIST) {
        target.as.seq->len = 0;
        return nv_void();
    }
    nv_throw("TypeError", "cannot drop primitive value");
    return nv_void();
}

static NovaVal nv_mem_call(const char* name, int argc, NovaVal* argv) {
    if (strcmp(name, "weak") == 0 && argc == 1) return nv_make_weak(argv[0]);
    if (strcmp(name, "drop") == 0 && argc == 1) return nv_drop_val(argv[0]);
    if (strcmp(name, "is_alive") == 0 && argc == 1) {
        NovaVal v = argv[0];
        if (v.kind == NV_OBJ) return nv_b(!v.as.obj->dropped);
        if (v.kind == NV_WEAK) return nv_b(!v.as.obj->dropped);
        if (v.kind == NV_PTR || v.kind == NV_BUFFER) return nv_b(!nv_find_block(v.as.ig)->freed);
        if (v.kind == NV_ARENA) return nv_b(nv_arena_is_active(v.as.ig));
        return nv_b(true);
    }
    if (strcmp(name, "alloc") == 0 && argc == 1) return nv_mem_alloc_kind(NV_PTR, nv_as_ig(argv[0]), 0);
    if (strcmp(name, "buffer") == 0 && argc == 1) return nv_mem_alloc_kind(NV_BUFFER, nv_as_ig(argv[0]), 0);
    if (strcmp(name, "realloc") == 0 && argc == 2) {
        NovaMemBlock* old = nv_find_block(argv[0].as.ig);
        if (old->freed) nv_throw("MemoryError", "use-after-free in realloc");
        int64_t n = nv_as_ig(argv[1]);
        NovaVal fresh = nv_mem_alloc_kind(NV_PTR, n, old->arena_id);
        NovaMemBlock* nb = nv_find_block(fresh.as.ig);
        size_t cp = old->len < nb->len ? old->len : nb->len;
        memcpy(nb->ptr, old->ptr, cp);
        free(old->ptr); old->ptr = NULL; old->freed = true;
        return fresh;
    }
    if (strcmp(name, "free") == 0 && argc == 1) { nv_mem_free_id(argv[0].as.ig); return nv_void(); }
    if ((strcmp(name, "read_byte") == 0 || strcmp(name, "read_u8") == 0) && argc == 2) {
        NovaMemBlock* blk = nv_find_block(argv[0].as.ig);
        int64_t off = nv_as_ig(argv[1]);
        nv_mem_check_bounds(blk, off, 1);
        return nv_ig((int64_t)blk->ptr[off]);
    }
    if ((strcmp(name, "write_byte") == 0 || strcmp(name, "write_u8") == 0) && argc == 3) {
        NovaMemBlock* blk = nv_find_block(argv[0].as.ig);
        int64_t off = nv_as_ig(argv[1]);
        nv_mem_check_bounds(blk, off, 1);
        blk->ptr[off] = (uint8_t)(nv_as_ig(argv[2]) & 0xff);
        return nv_void();
    }
    if (strcmp(name, "read_ig") == 0 && argc == 2) {
        NovaMemBlock* blk = nv_find_block(argv[0].as.ig);
        int64_t off = nv_as_ig(argv[1]);
        nv_mem_check_bounds(blk, off, 8);
        int64_t val = 0;
        memcpy(&val, blk->ptr + off, 8);
        return nv_ig(val);
    }
    if (strcmp(name, "write_ig") == 0 && argc == 3) {
        NovaMemBlock* blk = nv_find_block(argv[0].as.ig);
        int64_t off = nv_as_ig(argv[1]);
        int64_t val = nv_as_ig(argv[2]);
        nv_mem_check_bounds(blk, off, 8);
        memcpy(blk->ptr + off, &val, 8);
        return nv_void();
    }
    if (strcmp(name, "read_f") == 0 && argc == 2) {
        NovaMemBlock* blk = nv_find_block(argv[0].as.ig);
        int64_t off = nv_as_ig(argv[1]);
        nv_mem_check_bounds(blk, off, 8);
        double val = 0.0;
        memcpy(&val, blk->ptr + off, 8);
        return nv_f(val);
    }
    if (strcmp(name, "write_f") == 0 && argc == 3) {
        NovaMemBlock* blk = nv_find_block(argv[0].as.ig);
        int64_t off = nv_as_ig(argv[1]);
        double val = nv_as_double(argv[2]);
        nv_mem_check_bounds(blk, off, 8);
        memcpy(blk->ptr + off, &val, 8);
        return nv_void();
    }
    if (strcmp(name, "copy") == 0 && argc == 3) {
        NovaMemBlock* dst = nv_find_block(argv[0].as.ig);
        NovaMemBlock* src = nv_find_block(argv[1].as.ig);
        int64_t n = nv_as_ig(argv[2]);
        nv_mem_check_bounds(dst, 0, (size_t)n);
        nv_mem_check_bounds(src, 0, (size_t)n);
        memcpy(dst->ptr, src->ptr, (size_t)n);
        return nv_void();
    }
    if (strcmp(name, "is_valid") == 0 && argc == 1) return nv_b(!nv_find_block(argv[0].as.ig)->freed);
    if (strcmp(name, "addr") == 0 && argc == 1) return nv_ig(argv[0].as.ig);
    if (strcmp(name, "collect") == 0) return nv_ig(0);
    nv_throw("NameError", "unsupported mem function in AOT");
    return nv_void();
}

static NovaVal nv_mem_method(NovaVal target, const char* method, int argc, NovaVal* argv) {
    if (target.kind == NV_WEAK) {
        if (strcmp(method, "get") == 0) {
            if (target.as.obj->dropped) return nv_null();
            NovaVal r; r.kind = NV_OBJ; r.as.obj = target.as.obj; return r;
        }
        if (strcmp(method, "is_alive") == 0) return nv_b(!target.as.obj->dropped);
    }
    if (target.kind == NV_ARENA) {
        if (strcmp(method, "is_active") == 0) return nv_b(nv_arena_is_active(target.as.ig));
        if (strcmp(method, "alloc") == 0 && argc == 1) return nv_mem_alloc_kind(NV_PTR, nv_as_ig(argv[0]), target.as.ig);
        if (strcmp(method, "buffer") == 0 && argc == 1) return nv_mem_alloc_kind(NV_BUFFER, nv_as_ig(argv[0]), target.as.ig);
    }
    if (target.kind == NV_BUFFER || target.kind == NV_PTR) {
        NovaMemBlock* blk = nv_find_block(target.as.ig);
        if (strcmp(method, "len") == 0) {
            if (blk->freed) nv_throw("MemoryError", "use-after-free on released memory");
            return nv_ig((int64_t)blk->len);
        }
        if (strcmp(method, "is_valid") == 0) return nv_b(!blk->freed);
        if (strcmp(method, "free") == 0) { nv_mem_free_id(target.as.ig); return nv_void(); }
        if (strcmp(method, "resize") == 0 && argc == 1) {
            if (blk->freed) nv_throw("MemoryError", "use-after-free in resize");
            size_t ns = (size_t)nv_as_ig(argv[0]);
            blk->ptr = (uint8_t*)realloc(blk->ptr, ns > 0 ? ns : 1);
            if (ns > blk->len) memset(blk->ptr + blk->len, 0, ns - blk->len);
            blk->len = ns;
            return nv_void();
        }
        if ((strcmp(method, "read_u8") == 0 || strcmp(method, "read_byte") == 0) && argc == 1) {
            NovaVal pair[2] = { target, argv[0] }; return nv_mem_call("read_byte", 2, pair);
        }
        if ((strcmp(method, "write_u8") == 0 || strcmp(method, "write_byte") == 0) && argc == 2) {
            NovaVal tri[3] = { target, argv[0], argv[1] }; return nv_mem_call("write_byte", 3, tri);
        }
        if (strcmp(method, "read_ig") == 0 && argc == 1) {
            NovaVal pair[2] = { target, argv[0] }; return nv_mem_call("read_ig", 2, pair);
        }
        if (strcmp(method, "write_ig") == 0 && argc == 2) {
            NovaVal tri[3] = { target, argv[0], argv[1] }; return nv_mem_call("write_ig", 3, tri);
        }
        if (strcmp(method, "read_f") == 0 && argc == 1) {
            NovaVal pair[2] = { target, argv[0] }; return nv_mem_call("read_f", 2, pair);
        }
        if (strcmp(method, "write_f") == 0 && argc == 2) {
            NovaVal tri[3] = { target, argv[0], argv[1] }; return nv_mem_call("write_f", 3, tri);
        }
    }
    nv_throw("NameError", "unsupported memory method in AOT");
    return nv_void();
}
"#;

/// Lower a verified SSA NIR module into standalone portable C11 source.
pub fn emit_c(module: &NirModule) -> Result<String, String> {
    let mut out = String::from(C_RUNTIME_HEADER);
    out.push('\n');

    // Forward declarations for all NIR functions
    for f in &module.functions {
        let cname = c_fn_name(&f.name);
        let _ = writeln!(out, "static NovaVal {}(int argc, NovaVal* argv);", cname);
    }
    out.push('\n');

    // Emit static NovaClass metadata descriptors
    let mut emitted_classes = std::collections::HashSet::new();
    for cls in &module.classes {
        let cname = c_cls_name(&cls.name);
        let hier_sym = format!("{}_hier", cname);
        let methods_sym = format!("{}_methods", cname);
        let props_sym = format!("{}_props", cname);

        if !cls.hierarchy.is_empty() {
            let items: Vec<String> = cls
                .hierarchy
                .iter()
                .map(|h| format!("\"{}\"", escape_c_str(h)))
                .collect();
            let _ = writeln!(
                out,
                "static const char* {}[] = {{{}}};",
                hier_sym,
                items.join(", ")
            );
        }
        if !cls.methods.is_empty() {
            let mut mnames: Vec<_> = cls.methods.keys().collect();
            mnames.sort();
            let items: Vec<String> = mnames
                .iter()
                .map(|m| {
                    let full_fn = &cls.methods[*m];
                    format!(
                        "{{\"{}\", {}, {}, {}}}",
                        escape_c_str(m),
                        c_fn_name(full_fn),
                        cls.static_methods.contains(*m),
                        cls.class_methods.contains(*m)
                    )
                })
                .collect();
            let _ = writeln!(
                out,
                "static NovaMethod {}[] = {{{}}};",
                methods_sym,
                items.join(", ")
            );
        }
        if !cls.properties.is_empty() {
            let mut pnames: Vec<_> = cls.properties.keys().collect();
            pnames.sort();
            let items: Vec<String> = pnames
                .iter()
                .map(|p| {
                    let (g, s) = &cls.properties[*p];
                    let g_fn = g.as_ref().map_or("NULL".to_string(), |f| c_fn_name(f));
                    let s_fn = s.as_ref().map_or("NULL".to_string(), |f| c_fn_name(f));
                    format!("{{\"{}\", {}, {}}}", escape_c_str(p), g_fn, s_fn)
                })
                .collect();
            let _ = writeln!(
                out,
                "static NovaProp {}[] = {{{}}};",
                props_sym,
                items.join(", ")
            );
        }

        let parent_ptr = cls
            .parent
            .as_ref()
            .filter(|p| emitted_classes.contains(p.as_str()))
            .map_or("NULL".to_string(), |p| format!("&{}", c_cls_name(p)));
        let base_err = cls
            .base_error_kind
            .as_ref()
            .map_or("NULL".to_string(), |k| format!("\"{}\"", escape_c_str(k)));
        let hier_ptr = if cls.hierarchy.is_empty() {
            "NULL"
        } else {
            &hier_sym
        };
        let methods_ptr = if cls.methods.is_empty() {
            "NULL"
        } else {
            &methods_sym
        };
        let props_ptr = if cls.properties.is_empty() {
            "NULL"
        } else {
            &props_sym
        };

        let _ = writeln!(
            out,
            "static NovaClass {} = {{ \"{}\", {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, NULL, 0, 0 }};",
            cname,
            escape_c_str(&cls.name),
            parent_ptr,
            hier_ptr,
            cls.hierarchy.len(),
            cls.is_abstract,
            cls.is_frozen,
            base_err,
            methods_ptr,
            cls.methods.len(),
            props_ptr,
            cls.properties.len()
        );
        emitted_classes.insert(cls.name.clone());
    }
    if !module.classes.is_empty() {
        out.push('\n');
    }

    for f in &module.functions {
        emit_function(&mut out, f)?;
    }

    let entry_cname = c_fn_name(&module.entry_function);
    let _ = writeln!(
        out,
        "int main(void) {{\n    {}(0, NULL);\n    return 0;\n}}",
        entry_cname
    );
    Ok(out)
}

fn c_cls_name(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("nv_cls_{}", sanitized)
}

fn c_fn_name(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("nova_fn_{}", sanitized)
}

fn emit_function(out: &mut String, f: &NirFunction) -> Result<(), String> {
    let cname = c_fn_name(&f.name);
    let _ = writeln!(out, "static NovaVal {}(int argc, NovaVal* argv) {{", cname);
    let _ = writeln!(out, "    (void)argc; (void)argv;");
    let _ = writeln!(
        out,
        "    int _nv_try_base = nv_try_top; (void)_nv_try_base;"
    );

    // Collect all SSA value IDs defined in params and instructions
    let mut max_val: Option<usize> = None;
    for (_, vid, _) in &f.params {
        max_val = Some(max_val.map_or(vid.0, |m| m.max(vid.0)));
    }
    for bb in &f.blocks {
        for inst in &bb.insts {
            max_val = Some(max_val.map_or(inst.dest.0, |m| m.max(inst.dest.0)));
        }
    }
    if let Some(m) = max_val {
        for id in 0..=m {
            let _ = writeln!(out, "    NovaVal v{} = nv_null();", id);
        }
    }

    for (idx, (_, vid, _)) in f.params.iter().enumerate() {
        let _ = writeln!(out, "    if (argc > {}) v{} = argv[{}];", idx, vid.0, idx);
    }

    // Build edge-copy map for Phi nodes: (pred_bb, target_bb) -> Vec<(phi_dest, incoming_val)>
    let mut phi_copies: HashMap<(BlockId, BlockId), Vec<(ValueId, ValueId)>> = HashMap::new();
    for bb in &f.blocks {
        for inst in &bb.insts {
            if let NirOp::Phi(incoming) = &inst.op {
                for &(pred_bb, val_id) in incoming {
                    phi_copies
                        .entry((pred_bb, bb.id))
                        .or_default()
                        .push((inst.dest, val_id));
                }
            }
        }
    }

    for bb in &f.blocks {
        let _ = writeln!(out, "bb_{}:;", bb.id.0);
        for inst in &bb.insts {
            emit_inst(out, inst.dest, &inst.op)?;
        }
        if let Some(ref term) = bb.terminator {
            emit_terminator(out, bb.id, term, &phi_copies)?;
        }
    }

    let _ = writeln!(out, "    return nv_void();\n}}\n");
    Ok(())
}

fn emit_inst(out: &mut String, dest: ValueId, op: &NirOp) -> Result<(), String> {
    let d = format!("v{}", dest.0);
    match op {
        NirOp::Phi(_) => {}
        NirOp::Const(c) => match c {
            NirConst::Int(n) => {
                let _ = writeln!(out, "    {} = nv_ig({}LL);", d, n);
            }
            NirConst::Float(x) => {
                let _ = writeln!(out, "    {} = nv_f({:?});", d, x);
            }
            NirConst::Bool(b) => {
                let _ = writeln!(
                    out,
                    "    {} = nv_b({});",
                    d,
                    if *b { "true" } else { "false" }
                );
            }
            NirConst::Str(s) => {
                let _ = writeln!(out, "    {} = nv_s(\"{}\");", d, escape_c_str(s));
            }
            NirConst::Null => {
                let _ = writeln!(out, "    {} = nv_null();", d);
            }
        },
        NirOp::Unary { op: uop, operand } => match uop {
            UnaryOp::Neg => {
                let _ = writeln!(out, "    {} = nv_neg(v{});", d, operand.0);
            }
            UnaryOp::Not => {
                let _ = writeln!(out, "    {} = nv_b(!nv_as_bool(v{}));", d, operand.0);
            }
        },
        NirOp::Binary {
            op: bop,
            left,
            right,
        } => {
            let l = format!("v{}", left.0);
            let r = format!("v{}", right.0);
            match bop {
                BinaryOp::Add => {
                    let _ = writeln!(out, "    {} = nv_add({}, {});", d, l, r);
                }
                BinaryOp::Sub => {
                    let _ = writeln!(out, "    {} = nv_sub({}, {});", d, l, r);
                }
                BinaryOp::Mul => {
                    let _ = writeln!(out, "    {} = nv_mul({}, {});", d, l, r);
                }
                BinaryOp::Div => {
                    let _ = writeln!(out, "    {} = nv_div({}, {});", d, l, r);
                }
                BinaryOp::FloorDiv => {
                    let _ = writeln!(out, "    {} = nv_floordiv({}, {});", d, l, r);
                }
                BinaryOp::Mod => {
                    let _ = writeln!(out, "    {} = nv_mod({}, {});", d, l, r);
                }
                BinaryOp::Pow => {
                    let _ = writeln!(out, "    {} = nv_pow({}, {});", d, l, r);
                }
                BinaryOp::BitOr => {
                    let _ = writeln!(out, "    {} = nv_bitor({}, {});", d, l, r);
                }
                BinaryOp::BitAnd => {
                    let _ = writeln!(out, "    {} = nv_bitand({}, {});", d, l, r);
                }
                BinaryOp::BitXor => {
                    let _ = writeln!(out, "    {} = nv_bitxor({}, {});", d, l, r);
                }
                BinaryOp::In => {
                    let _ = writeln!(out, "    {} = nv_b(nv_in({}, {}));", d, l, r);
                }
                BinaryOp::Eq => {
                    let _ = writeln!(out, "    {} = nv_b(nv_strict_eq({}, {}));", d, l, r);
                }
                BinaryOp::NotEq => {
                    let _ = writeln!(out, "    {} = nv_b(!nv_strict_eq({}, {}));", d, l, r);
                }
                BinaryOp::Lt => {
                    let _ = writeln!(out, "    {} = nv_b(nv_cmp_lt({}, {}));", d, l, r);
                }
                BinaryOp::LtEq => {
                    let _ = writeln!(out, "    {} = nv_b(nv_cmp_le({}, {}));", d, l, r);
                }
                BinaryOp::Gt => {
                    let _ = writeln!(out, "    {} = nv_b(nv_cmp_gt({}, {}));", d, l, r);
                }
                BinaryOp::GtEq => {
                    let _ = writeln!(out, "    {} = nv_b(nv_cmp_ge({}, {}));", d, l, r);
                }
                BinaryOp::And => {
                    let _ = writeln!(
                        out,
                        "    {} = nv_b(nv_as_bool({}) && nv_as_bool({}));",
                        d, l, r
                    );
                }
                BinaryOp::Or => {
                    let _ = writeln!(
                        out,
                        "    {} = nv_b(nv_as_bool({}) || nv_as_bool({}));",
                        d, l, r
                    );
                }
                BinaryOp::Is => {
                    let _ = writeln!(out, "    {} = nv_b(nv_strict_eq({}, {}));", d, l, r);
                }
            }
        }
        NirOp::MakeCollection { kind, items } => {
            let ck = match kind {
                NirCollectionKind::List => "NV_LIST",
                NirCollectionKind::Tuple => "NV_TUPLE",
                NirCollectionKind::Set => "NV_LIST",
            };
            if items.is_empty() {
                let _ = writeln!(out, "    {} = nv_make_seq({}, 0, NULL);", d, ck);
            } else {
                let args: Vec<String> = items.iter().map(|v| format!("v{}", v.0)).collect();
                let _ = writeln!(
                    out,
                    "    {{ NovaVal _elems[] = {{{}}}; {} = nv_make_seq({}, {}, _elems); }}",
                    args.join(", "),
                    d,
                    ck,
                    items.len()
                );
            }
        }
        NirOp::Index { target, index } => {
            let _ = writeln!(out, "    {} = nv_index(v{}, v{});", d, target.0, index.0);
        }
        NirOp::Slice {
            target,
            start,
            stop,
            step,
        } => {
            let (hs, sv) = start.map_or((false, "nv_null()".to_string()), |v| {
                (true, format!("v{}", v.0))
            });
            let (he, ev) = stop.map_or((false, "nv_null()".to_string()), |v| {
                (true, format!("v{}", v.0))
            });
            let (hst, stv) = step.map_or((false, "nv_null()".to_string()), |v| {
                (true, format!("v{}", v.0))
            });
            let _ = writeln!(
                out,
                "    {} = nv_slice(v{}, {}, {}, {}, {}, {}, {});",
                d, target.0, hs, sv, he, ev, hst, stv
            );
        }
        NirOp::IndexStore {
            target,
            index,
            value,
        } => {
            let _ = writeln!(
                out,
                "    nv_index_set(v{}, v{}, v{}); {} = nv_void();",
                target.0, index.0, value.0, d
            );
        }
        NirOp::MakeClosure { fn_name, .. } => {
            let _ = writeln!(out, "    {} = nv_fn_val({});", d, c_fn_name(fn_name));
        }
        NirOp::Call { callee, args } => {
            if callee == "print" {
                if args.is_empty() {
                    let _ = writeln!(out, "    {} = nv_builtin_print(0, NULL);", d);
                } else {
                    let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                    let _ = writeln!(
                        out,
                        "    {{ NovaVal _args[] = {{{}}}; {} = nv_builtin_print({}, _args); }}",
                        list.join(", "),
                        d,
                        args.len()
                    );
                }
            } else if callee == "len" && args.len() == 1 {
                let _ = writeln!(out, "    {} = nv_builtin_len(v{});", d, args[0].0);
            } else if callee == "str" && args.len() == 1 {
                let _ = writeln!(out, "    {} = nv_cast_s(v{});", d, args[0].0);
            } else if callee == "type" && args.len() == 1 {
                let _ = writeln!(out, "    {} = nv_builtin_type(v{});", d, args[0].0);
            } else if callee == "isinstance" && args.len() >= 2 {
                let _ = writeln!(
                    out,
                    "    {} = nv_builtin_isinstance(v{}, v{});",
                    d, args[0].0, args[1].0
                );
            } else if callee == "issubclass" && args.len() >= 2 {
                let _ = writeln!(
                    out,
                    "    {} = nv_builtin_issubclass(v{}, v{});",
                    d, args[0].0, args[1].0
                );
            } else if callee == "assert" {
                if args.is_empty() {
                    let _ = writeln!(out, "    {} = nv_builtin_assert(0, NULL);", d);
                } else {
                    let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                    let _ = writeln!(
                        out,
                        "    {{ NovaVal _args[] = {{{}}}; {} = nv_builtin_assert({}, _args); }}",
                        list.join(", "),
                        d,
                        args.len()
                    );
                }
            } else if callee == "assert_eq" {
                if args.is_empty() {
                    let _ = writeln!(out, "    {} = nv_builtin_assert_eq(0, NULL);", d);
                } else {
                    let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                    let _ = writeln!(
                        out,
                        "    {{ NovaVal _args[] = {{{}}}; {} = nv_builtin_assert_eq({}, _args); }}",
                        list.join(", "),
                        d,
                        args.len()
                    );
                }
            } else if callee == "drop" && args.len() == 1 {
                let _ = writeln!(out, "    {} = nv_drop_val(v{});", d, args[0].0);
            } else if (callee == "Weak" || callee == "weak") && args.len() == 1 {
                let _ = writeln!(out, "    {} = nv_make_weak(v{});", d, args[0].0);
            } else if let Some(mfn) = callee.strip_prefix("mem.") {
                if args.is_empty() {
                    let _ = writeln!(
                        out,
                        "    {} = nv_mem_call(\"{}\", 0, NULL);",
                        d,
                        escape_c_str(mfn)
                    );
                } else {
                    let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                    let _ = writeln!(
                        out,
                        "    {{ NovaVal _args[] = {{{}}}; {} = nv_mem_call(\"{}\", {}, _args); }}",
                        list.join(", "),
                        d,
                        escape_c_str(mfn),
                        args.len()
                    );
                }
            } else if crate::runtime::RuntimeErrorKind::from_name(callee).is_some() {
                if let Some(a0) = args.first() {
                    let _ = writeln!(
                        out,
                        "    {} = nv_make_err_val(\"{}\", nv_to_cstr(v{}), NULL, 0, NULL, 0);",
                        d,
                        escape_c_str(callee),
                        a0.0
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "    {} = nv_make_err_val(\"{}\", \"{}\", NULL, 0, NULL, 0);",
                        d,
                        escape_c_str(callee),
                        escape_c_str(callee)
                    );
                }
            } else if args.is_empty() {
                let _ = writeln!(out, "    {} = {}(0, NULL);", d, c_fn_name(callee));
            } else {
                let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                let _ = writeln!(
                    out,
                    "    {{ NovaVal _args[] = {{{}}}; {} = {}({}, _args); }}",
                    list.join(", "),
                    d,
                    c_fn_name(callee),
                    args.len()
                );
            }
        }
        NirOp::CallValue { callee, args } => {
            if args.is_empty() {
                let _ = writeln!(out, "    {} = nv_call_val(v{}, 0, NULL);", d, callee.0);
            } else {
                let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                let _ = writeln!(
                    out,
                    "    {{ NovaVal _args[] = {{{}}}; {} = nv_call_val(v{}, {}, _args); }}",
                    list.join(", "),
                    d,
                    callee.0,
                    args.len()
                );
            }
        }
        NirOp::FieldAccess { target, field } => {
            let _ = writeln!(
                out,
                "    {} = nv_get_field(v{}, \"{}\");",
                d,
                target.0,
                escape_c_str(field)
            );
        }
        NirOp::FieldStore {
            target,
            field,
            value,
        } => {
            let _ = writeln!(
                out,
                "    {} = nv_set_field(v{}, \"{}\", v{});",
                d,
                target.0,
                escape_c_str(field),
                value.0
            );
        }
        NirOp::ClassRef(name) => {
            let _ = writeln!(out, "    {} = nv_class_val(&{});", d, c_cls_name(name));
        }
        NirOp::NewInstance { class_name, args } => {
            if args.is_empty() {
                let _ = writeln!(
                    out,
                    "    {} = nv_new_instance(&{}, 0, NULL);",
                    d,
                    c_cls_name(class_name)
                );
            } else {
                let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                let _ = writeln!(
                    out,
                    "    {{ NovaVal _args[] = {{{}}}; {} = nv_new_instance(&{}, {}, _args); }}",
                    list.join(", "),
                    d,
                    c_cls_name(class_name),
                    args.len()
                );
            }
        }
        NirOp::MethodCall {
            target,
            method,
            args,
        } => {
            if args.is_empty() {
                let _ = writeln!(
                    out,
                    "    {} = nv_method_call(v{}, \"{}\", 0, NULL);",
                    d,
                    target.0,
                    escape_c_str(method)
                );
            } else {
                let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                let _ = writeln!(
                    out,
                    "    {{ NovaVal _args[] = {{{}}}; {} = nv_method_call(v{}, \"{}\", {}, _args); }}",
                    list.join(", "),
                    d,
                    target.0,
                    escape_c_str(method),
                    args.len()
                );
            }
        }
        NirOp::SuperMethodCall {
            class_name,
            receiver,
            method,
            args,
        } => {
            if args.is_empty() {
                let _ = writeln!(
                    out,
                    "    {} = nv_super_call(&{}, v{}, \"{}\", 0, NULL);",
                    d,
                    c_cls_name(class_name),
                    receiver.0,
                    escape_c_str(method)
                );
            } else {
                let list: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
                let _ = writeln!(
                    out,
                    "    {{ NovaVal _args[] = {{{}}}; {} = nv_super_call(&{}, v{}, \"{}\", {}, _args); }}",
                    list.join(", "),
                    d,
                    c_cls_name(class_name),
                    receiver.0,
                    escape_c_str(method),
                    args.len()
                );
            }
        }
        NirOp::GetCaughtError => {
            let _ = writeln!(out, "    {} = nv_get_caught_error();", d);
        }
        NirOp::ErrorMatches { error, type_name } => {
            let _ = writeln!(
                out,
                "    {} = nv_err_matches(v{}, \"{}\");",
                d,
                error.0,
                escape_c_str(type_name)
            );
        }
        NirOp::ArenaEnter => {
            let _ = writeln!(out, "    {} = nv_arena_enter();", d);
        }
        NirOp::ArenaExit(aid) => {
            let _ = writeln!(out, "    nv_arena_exit(v{});", aid.0);
        }
        NirOp::CheckType { value, .. } | NirOp::CheckNonNull { value } => {
            let _ = writeln!(out, "    {} = v{};", d, value.0);
        }
        NirOp::Cast { value, target } => {
            use crate::ast::TypeExpr;
            let fn_name = match target {
                TypeExpr::Ig => "nv_cast_ig",
                TypeExpr::F => "nv_cast_f",
                TypeExpr::B => "nv_cast_b",
                TypeExpr::S => "nv_cast_s",
                _ => return Err(format!("AOT C backend cannot cast to '{}'", target)),
            };
            let _ = writeln!(out, "    {} = {}(v{});", d, fn_name, value.0);
        }
        NirOp::ParallelReduce {
            op: pop,
            items,
            predicate,
        } => match pop {
            NirParallelOp::Sum => {
                let _ = writeln!(out, "    {} = nv_parallel_sum(v{});", d, items.0);
            }
            NirParallelOp::Min => {
                let _ = writeln!(out, "    {} = nv_parallel_minmax(v{}, false);", d, items.0);
            }
            NirParallelOp::Max => {
                let _ = writeln!(out, "    {} = nv_parallel_minmax(v{}, true);", d, items.0);
            }
            NirParallelOp::Count => {
                let pred = predicate.ok_or("parallel.count missing predicate")?;
                let _ = writeln!(
                    out,
                    "    {} = nv_parallel_count(v{}, v{});",
                    d, items.0, pred.0
                );
            }
        },
        NirOp::TryBegin { catch_block } => {
            let _ = writeln!(
                out,
                "    nv_try_top++; if (setjmp(nv_try_stack[nv_try_top].env) != 0) {{ nv_try_top--; goto bb_{}; }}",
                catch_block.0
            );
        }
        NirOp::TryEnd => {
            let _ = writeln!(out, "    if (nv_try_top >= 0) nv_try_top--;");
        }
        other => {
            return Err(format!(
                "AOT C backend does not yet support NIR op {:?}",
                other
            ));
        }
    }
    Ok(())
}

fn emit_terminator(
    out: &mut String,
    from_bb: BlockId,
    term: &Terminator,
    phi_copies: &HashMap<(BlockId, BlockId), Vec<(ValueId, ValueId)>>,
) -> Result<(), String> {
    match term {
        Terminator::Jump(target) => {
            emit_phi_edge(out, from_bb, *target, phi_copies, "    ");
            let _ = writeln!(out, "    goto bb_{};", target.0);
        }
        Terminator::CondBranch {
            cond,
            then_bb,
            else_bb,
        } => {
            let _ = writeln!(out, "    if (nv_as_bool(v{})) {{", cond.0);
            emit_phi_edge(out, from_bb, *then_bb, phi_copies, "        ");
            let _ = writeln!(out, "        goto bb_{};", then_bb.0);
            let _ = writeln!(out, "    }} else {{");
            emit_phi_edge(out, from_bb, *else_bb, phi_copies, "        ");
            let _ = writeln!(out, "        goto bb_{};", else_bb.0);
            let _ = writeln!(out, "    }}");
        }
        Terminator::Return(Some(v)) => {
            let _ = writeln!(out, "    nv_try_top = _nv_try_base; return v{};", v.0);
        }
        Terminator::Return(None) => {
            let _ = writeln!(out, "    nv_try_top = _nv_try_base; return nv_void();");
        }
        Terminator::Throw(v) => {
            if let Some(vid) = v {
                let _ = writeln!(out, "    nv_throw_val(v{});", vid.0);
            } else {
                let _ = writeln!(out, "    nv_throw_val(nv_null());");
            }
        }
    }
    Ok(())
}

fn emit_phi_edge(
    out: &mut String,
    from_bb: BlockId,
    to_bb: BlockId,
    phi_copies: &HashMap<(BlockId, BlockId), Vec<(ValueId, ValueId)>>,
    indent: &str,
) {
    if let Some(copies) = phi_copies.get(&(from_bb, to_bb)) {
        for (dest, src) in copies {
            let _ = writeln!(out, "{}v{} = v{};", indent, dest.0, src.0);
        }
    }
}

fn escape_c_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}
