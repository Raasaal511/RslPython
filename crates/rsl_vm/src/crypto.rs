//! The modules `hashlib` and `hmac`, and the secure random functions behind `secrets` and `uuid`.

use std::any::Any;
use std::fmt;
use std::hint::black_box;

use aws_lc_rs::digest::{self, Context};
use md5::{Digest as _, Md5};

use crate::builtins::{given, natives, option, text};
use crate::bytes;
use crate::dict::Dict;
use crate::error::{Result, raise, type_error, value_error};
use crate::http::{Opaque, opaque, with_opaque};
use crate::random::{self, System};
use crate::value::{BuiltinType, Native, Value};

/// Hash functions that the modules offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

const ALGORITHMS: [Algorithm; 6] = [
    Algorithm::Md5,
    Algorithm::Sha1,
    Algorithm::Sha224,
    Algorithm::Sha256,
    Algorithm::Sha384,
    Algorithm::Sha512,
];

impl Algorithm {
    /// Finds an algorithm by name, as OpenSSL does: without regard to case.
    fn named(name: &str) -> Result<Self> {
        let lower = name.to_ascii_lowercase();
        ALGORITHMS
            .into_iter()
            .find(|algorithm| algorithm.name() == lower)
            .ok_or_else(|| value_error(format!("unsupported hash type {name}")))
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }

    const fn digest_size(self) -> usize {
        match self {
            Self::Md5 => 16,
            Self::Sha1 => 20,
            Self::Sha224 => 28,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    const fn block_size(self) -> usize {
        match self {
            Self::Sha384 | Self::Sha512 => 128,
            _ => 64,
        }
    }
}

/// State of a hash function.
#[derive(Clone)]
pub enum Hasher {
    Md5(Box<Md5>),
    Sha(Box<Context>),
}

impl fmt::Debug for Hasher {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("Hasher")
    }
}

impl Hasher {
    pub fn new(algorithm: Algorithm) -> Self {
        let sha = |algorithm| Self::Sha(Box::new(Context::new(algorithm)));
        match algorithm {
            Algorithm::Md5 => Self::Md5(Box::default()),
            Algorithm::Sha1 => sha(&digest::SHA1_FOR_LEGACY_USE_ONLY),
            Algorithm::Sha224 => sha(&digest::SHA224),
            Algorithm::Sha256 => sha(&digest::SHA256),
            Algorithm::Sha384 => sha(&digest::SHA384),
            Algorithm::Sha512 => sha(&digest::SHA512),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Md5(state) => state.update(data),
            Self::Sha(state) => state.update(data),
        }
    }

    /// Feeds data and returns the state, for chains of calls.
    #[must_use]
    pub fn chain(mut self, data: &[u8]) -> Self {
        self.update(data);
        self
    }

    /// Returns the digest of what was fed so far. The state stays usable.
    pub fn finish(&self) -> Vec<u8> {
        match self {
            Self::Md5(state) => state.as_ref().clone().finalize().to_vec(),
            Self::Sha(state) => state.as_ref().clone().finish().as_ref().to_vec(),
        }
    }
}

// Objects --------------------------------------------------------------------------------------

/// Object that `hashlib.sha256()` and the others return.
#[derive(Debug)]
struct Hash {
    algorithm: Algorithm,
    hasher: Hasher,
}

/// Object that `hmac.new()` returns.
#[derive(Clone, Debug)]
struct Mac {
    algorithm: Algorithm,
    inner: Hasher,
    outer: Hasher,
}

impl Mac {
    fn new(algorithm: Algorithm, key: &[u8]) -> Self {
        let block = algorithm.block_size();
        let mut key = if key.len() > block {
            Hasher::new(algorithm).chain(key).finish()
        } else {
            key.to_vec()
        };
        key.resize(block, 0);
        let pad = |byte: u8| key.iter().map(|key| key ^ byte).collect::<Vec<u8>>();
        Self {
            algorithm,
            inner: Hasher::new(algorithm).chain(&pad(0x36)),
            outer: Hasher::new(algorithm).chain(&pad(0x5c)),
        }
    }

    fn finish(&self) -> Vec<u8> {
        self.outer.clone().chain(&self.inner.finish()).finish()
    }
}

/// Fields and methods that both kinds of objects have.
macro_rules! digest_object {
    ($type:ty, $kind:expr, $methods:ident, $name:expr) => {
        impl Opaque for $type {
            fn kind(&self) -> BuiltinType {
                $kind
            }

            fn methods(&self) -> &'static [Native] {
                $methods
            }

            fn field(&self, name: &str) -> Option<Value> {
                match name {
                    "name" => Some(Value::str($name(self))),
                    "digest_size" => Some(Value::len(self.algorithm.digest_size())),
                    "block_size" => Some(Value::len(self.algorithm.block_size())),
                    _ => None,
                }
            }

            fn as_any(&mut self) -> &mut dyn Any {
                self
            }
        }
    };
}

digest_object!(Hash, BuiltinType::Hash, HASH_METHODS, |hash: &Hash| hash
    .algorithm
    .name()
    .to_string());
digest_object!(Mac, BuiltinType::Hmac, MAC_METHODS, |mac: &Mac| format!(
    "hmac-{}",
    mac.algorithm.name()
));

/// Reads bytes to hash. Text must be encoded first, as in Python.
fn data(value: &Value) -> Result<&[u8]> {
    match value {
        Value::Bytes(data) => Ok(data),
        Value::Str(_) => Err(type_error("Strings must be encoded before hashing")),
        _ => Err(type_error("object supporting the buffer API required")),
    }
}

/// Reads a byte string where Python uses the buffer protocol directly.
fn buffer(value: &Value) -> Result<&[u8]> {
    match value {
        Value::Bytes(data) => Ok(data),
        other => Err(type_error(format!(
            "a bytes-like object is required, not '{}'",
            other.type_name()
        ))),
    }
}

fn this<T: Opaque, R>(args: &[Value], function: impl FnOnce(&mut T) -> R) -> Result<R> {
    with_opaque(&args[0], function).ok_or_else(|| type_error("the method belongs to another type"))
}

static HASH_METHODS: &[Native] = natives! {
    "copy"("self") 1 |_, args| {
        this(args, |hash: &mut Hash| opaque(Hash { algorithm: hash.algorithm, hasher: hash.hasher.clone() }))
    };
    "digest"("self") 1 |_, args| this(args, |hash: &mut Hash| bytes::value(hash.hasher.finish()));
    "hexdigest"("self") 1 |_, args| {
        this(args, |hash: &mut Hash| Value::str(bytes::hex(&hash.hasher.finish(), "")))
    };
    "update"("self", "data") 2 |_, args| {
        let data = data(&args[1])?;
        this(args, |hash: &mut Hash| hash.hasher.update(data))?;
        Ok(Value::None)
    };
};

static MAC_METHODS: &[Native] = natives! {
    "copy"("self") 1 |_, args| this(args, |mac: &mut Mac| opaque(mac.clone()));
    "digest"("self") 1 |_, args| this(args, |mac: &mut Mac| bytes::value(mac.finish()));
    "hexdigest"("self") 1 |_, args| {
        this(args, |mac: &mut Mac| Value::str(bytes::hex(&mac.finish(), "")))
    };
    "update"("self", "msg") 2 |_, args| {
        let data = data(&args[1])?;
        this(args, |mac: &mut Mac| {
            mac.inner.update(data);
        })?;
        Ok(Value::None)
    };
};

// hashlib --------------------------------------------------------------------------------------

fn construct(algorithm: Algorithm, data_argument: Option<&Value>) -> Result {
    let mut hasher = Hasher::new(algorithm);
    if let Some(value) = data_argument {
        hasher.update(data(value)?);
    }
    Ok(opaque(Hash { algorithm, hasher }))
}

fn name_set() -> Value {
    let mut names = Dict::with_capacity(ALGORITHMS.len());
    for algorithm in ALGORITHMS {
        names.insert_str(algorithm.name(), Value::None);
    }
    Value::set(names)
}

/// Constants of the module `hashlib`.
pub fn hashlib_constants() -> Vec<(&'static str, Value)> {
    vec![
        ("algorithms_available", name_set()),
        ("algorithms_guaranteed", name_set()),
    ]
}

/// Functions of the module `hashlib`.
pub static HASHLIB: &[Native] = natives! {
    "md5"("string", "usedforsecurity") 0 |_, args| construct(Algorithm::Md5, option(args, 0));
    "new"("name", "data", "usedforsecurity") 1 |_, args| {
        let name = text(&args[0], "new()")?;
        construct(Algorithm::named(&name)?, option(args, 1))
    };
    "pbkdf2_hmac"("hash_name", "password", "salt", "iterations", "dklen") 4 |_, args| {
        let algorithm = Algorithm::named(&text(&args[0], "pbkdf2_hmac()")?)?;
        let iterations = random::small_index(&args[3])?;
        let iterations = u64::try_from(iterations)
            .ok()
            .filter(|count| *count > 0)
            .ok_or_else(|| value_error("iteration value must be greater than 0."))?;
        let length = match option(args, 4) {
            Some(length) => usize::try_from(random::small_index(length)?)
                .ok()
                .filter(|length| *length > 0)
                .ok_or_else(|| value_error("key length must be greater than 0."))?,
            None => algorithm.digest_size(),
        };
        if length > MAX_KEY_LENGTH {
            return Err(raise("OverflowError", "key length is too great"));
        }
        let mac = Mac::new(algorithm, buffer(&args[1])?);
        Ok(bytes::value(pbkdf2(&mac, buffer(&args[2])?, iterations, length)))
    };
    "sha1"("string", "usedforsecurity") 0 |_, args| construct(Algorithm::Sha1, option(args, 0));
    "sha224"("string", "usedforsecurity") 0 |_, args| construct(Algorithm::Sha224, option(args, 0));
    "sha256"("string", "usedforsecurity") 0 |_, args| construct(Algorithm::Sha256, option(args, 0));
    "sha384"("string", "usedforsecurity") 0 |_, args| construct(Algorithm::Sha384, option(args, 0));
    "sha512"("string", "usedforsecurity") 0 |_, args| construct(Algorithm::Sha512, option(args, 0));
};

/// Largest `dklen` of `pbkdf2_hmac`.
const MAX_KEY_LENGTH: usize = 1 << 30;

/// PBKDF2 of RFC 8018 with the pad states of `mac` already computed from the password.
fn pbkdf2(mac: &Mac, salt: &[u8], iterations: u64, length: usize) -> Vec<u8> {
    let mut key = Vec::with_capacity(length);
    let mut block = 1u32;
    while key.len() < length {
        let mut first = mac.clone();
        first.inner.update(salt);
        first.inner.update(&block.to_be_bytes());
        let mut last = first.finish();
        let mut sum = last.clone();
        for _ in 1..iterations {
            let mut next = mac.clone();
            next.inner.update(&last);
            last = next.finish();
            for (sum, byte) in sum.iter_mut().zip(&last) {
                *sum ^= byte;
            }
        }
        let take = (length - key.len()).min(sum.len());
        key.extend_from_slice(&sum[..take]);
        block += 1;
    }
    key
}

// hmac -----------------------------------------------------------------------------------------

/// Finds the algorithm for the argument `digestmod`: a name or a function of `hashlib`.
fn digestmod(value: Option<&Value>) -> Result<Algorithm> {
    match value {
        Some(Value::Str(name)) => Algorithm::named(name),
        Some(Value::Native(native)) => ALGORITHMS
            .into_iter()
            .find(|algorithm| algorithm.name() == native.name)
            .ok_or_else(|| value_error(format!("unsupported hash type {}", native.name))),
        Some(_) => Err(type_error(
            "digestmod must be a hash name or a hashlib function",
        )),
        None => Err(type_error("Missing required argument 'digestmod'.")),
    }
}

fn key(value: &Value) -> Result<&[u8]> {
    match value {
        Value::Bytes(key) => Ok(key),
        other => Err(type_error(format!(
            "key: expected bytes or bytearray, but got '{}'",
            other.type_name()
        ))),
    }
}

/// Functions of the module `hmac`.
pub static HMAC: &[Native] = natives! {
    "compare_digest"("a", "b") 2 |_, args| compare_digest(&args[0], &args[1]);
    "digest"("key", "msg", "digest") 3 |_, args| {
        let mut mac = Mac::new(digestmod(given(args, 2))?, key(&args[0])?);
        mac.inner.update(buffer(&args[1])?);
        Ok(bytes::value(mac.finish()))
    };
    "new"("key", "msg", "digestmod") 1 |_, args| {
        let algorithm = digestmod(option(args, 2))?;
        let mut mac = Mac::new(algorithm, key(&args[0])?);
        if let Some(message) = option(args, 1) {
            mac.inner.update(data(message)?);
        }
        Ok(opaque(mac))
    };
};

/// Compares two strings of ASCII or two byte strings, in time that depends on lengths only.
fn compare_digest(a: &Value, b: &Value) -> Result {
    let (a, b) = match (a, b) {
        (Value::Str(a), Value::Str(b)) => {
            if !a.is_ascii() || !b.is_ascii() {
                return Err(type_error(
                    "comparing strings with non-ASCII characters is not supported",
                ));
            }
            (a.as_bytes(), b.as_bytes())
        }
        (a, b) if matches!(a, Value::Bytes(_)) || matches!(b, Value::Bytes(_)) => {
            (buffer(a)?, buffer(b)?)
        }
        (a, b) => {
            return Err(type_error(format!(
                "unsupported operand types(s) or combination of types: '{}' and '{}'",
                a.type_name(),
                b.type_name()
            )));
        }
    };
    // The loop runs over all of `a`, whatever the first difference is.
    let mut difference = u8::from(a.len() != b.len());
    for (index, byte) in a.iter().enumerate() {
        let other = if b.is_empty() { 0 } else { b[index % b.len()] };
        difference |= black_box(byte ^ other);
    }
    Ok(Value::Bool(black_box(difference) == 0))
}

// secrets --------------------------------------------------------------------------------------

/// Functions of the module `_crypto`.
pub static SECRETS: &[Native] = natives! {
    "compare_digest"("a", "b") 2 |_, args| compare_digest(&args[0], &args[1]);
    "randbelow"("n") 1 |_, args| {
        let n = random::index(&args[0])?;
        random::below_value(&mut System, &n, "Upper bound must be positive.")
    };
    "token_bytes"("nbytes") 0 |_, args| {
        let count = match option(args, 0) {
            Some(count) => random::small_index(count)?,
            None => 32,
        };
        let count = usize::try_from(count)
            .map_err(|_| value_error("negative argument not allowed"))?;
        if count > MAX_KEY_LENGTH {
            return Err(raise("MemoryError", "too many random bytes"));
        }
        let mut out = vec![0; count];
        random::fill(&mut out)?;
        Ok(bytes::value(out))
    };
};
