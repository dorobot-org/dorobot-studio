// Keep the original Zealot safetensors payload. The native loader ignores additional metadata.
pub const PACKAGE_ID: &str = env!("WALK_PACKAGE_ID");

fn checkpoint_header(bytes:&[u8]) -> std::io::Result<(usize,serde_json::Value)> {
    use std::io::{Error,ErrorKind};
    let bad=|| Error::new(ErrorKind::InvalidData,"invalid safetensors header");
    let prefix: [u8;8]=bytes.get(..8).ok_or_else(bad)?.try_into().map_err(|_|bad())?;
    let end=usize::try_from(u64::from_le_bytes(prefix)).ok().and_then(|n|n.checked_add(8)).ok_or_else(bad)?;
    let header=serde_json::from_slice(bytes.get(8..end).ok_or_else(bad)?)?;
    Ok((end,header))
}

fn walk_tagged_bytes(bytes:&[u8]) -> std::io::Result<Vec<u8>> {
    let (end,mut header)=checkpoint_header(bytes)?;
    header["__metadata__"]["dorobot_walk_contract"]=serde_json::Value::String(PACKAGE_ID.into());
    let mut encoded=serde_json::to_vec(&header)?;
    encoded.resize(encoded.len().next_multiple_of(8),b' ');
    let mut tagged=Vec::with_capacity(8+encoded.len()+bytes.len()-end);
    tagged.extend_from_slice(&(encoded.len() as u64).to_le_bytes());
    tagged.extend_from_slice(&encoded);
    tagged.extend_from_slice(&bytes[end..]);
    Ok(tagged)
}

pub fn load_walk_checkpoint(path:&str) -> std::io::Result<zealot_rl::ActorCritic> {
    let bytes=std::fs::read(path)?;
    let (_,header)=checkpoint_header(&bytes)?;
    if header["__metadata__"]["dorobot_walk_contract"].as_str()!=Some(PACKAGE_ID) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,"wrong or missing walk23 feedback package"));
    }
    zealot_rl::ActorCritic::load_from_bytes(&bytes)
}

pub fn save_walk_checkpoint(ac:&zealot_rl::ActorCritic,path:&str) -> std::io::Result<()> {
    let stage=format!("{path}.saving");
    ac.save(&stage)?;
    let tagged=walk_tagged_bytes(&std::fs::read(&stage)?)?;
    std::fs::write(&stage,tagged)?;
    std::fs::rename(stage,path)
}
