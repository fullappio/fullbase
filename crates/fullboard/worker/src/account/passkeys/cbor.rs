// Authenticator data uses definite-length CBOR (CTAP2). Bound nesting and
// collection size before allocating, and consume every byte of signed data.
pub(super) enum Value<'a> {
    Integer(i64),
    Bytes(&'a [u8]),
    Text(&'a str),
    Map(Vec<(Value<'a>, Value<'a>)>),
    Other,
}

impl<'a> Value<'a> {
    pub fn get(&self, key: i64) -> Option<&Self> {
        self.find(|item| matches!(item, Self::Integer(number) if *number == key))
    }

    pub fn field(&self, key: &str) -> Option<&Self> {
        self.find(|item| matches!(item, Self::Text(name) if *name == key))
    }

    fn find(&self, cmp: impl Fn(&Self) -> bool) -> Option<&Self> {
        let Self::Map(values) = self else { return None };
        let mut found = values.iter().filter(|(key, _)| cmp(key));
        let (_, value) = found.next()?;
        found.next().is_none().then_some(value)
    }

    pub fn integer(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    pub fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            Self::Bytes(value) => Some(value),
            _ => None,
        }
    }
}

pub(super) fn parse<'a>(input: &mut &'a [u8]) -> Option<Value<'a>> {
    read(input, 0)
}

fn read<'a>(input: &mut &'a [u8], depth: usize) -> Option<Value<'a>> {
    if depth > 12 {
        return None;
    }
    let initial = take(input, 1)?[0];
    let kind = initial >> 5;
    let argument = match initial & 31 {
        n @ 0..=23 => u64::from(n),
        24 => u64::from(take(input, 1)?[0]),
        25 => u64::from(u16::from_be_bytes(take(input, 2)?.try_into().ok()?)),
        26 => u64::from(u32::from_be_bytes(take(input, 4)?.try_into().ok()?)),
        27 => u64::from_be_bytes(take(input, 8)?.try_into().ok()?),
        _ => return None,
    };
    match kind {
        0 => Some(Value::Integer(argument.try_into().ok()?)),
        1 => Some(Value::Integer(-1 - i64::try_from(argument).ok()?)),
        2 => Some(Value::Bytes(take(input, argument.try_into().ok()?)?)),
        3 => Some(Value::Text(std::str::from_utf8(take(input, argument.try_into().ok()?)?).ok()?)),
        4 if argument <= 256 => {
            for _ in 0..argument {
                read(input, depth + 1)?;
            }
            Some(Value::Other)
        }
        5 if argument <= 256 => {
            let mut map = Vec::with_capacity(argument as usize);
            for _ in 0..argument {
                map.push((read(input, depth + 1)?, read(input, depth + 1)?));
            }
            Some(Value::Map(map))
        }
        7 => Some(Value::Other),
        _ => None,
    }
}

pub(super) fn take<'a>(input: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
    let (head, tail) = input.split_at_checked(length)?;
    *input = tail;
    Some(head)
}
