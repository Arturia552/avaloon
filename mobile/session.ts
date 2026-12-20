import type {LanDiscoveredPeer,PairLink} from '../shared/remote-protocol';

export type Identity={id:string;seed:string};
export type Binding={pc:string;url:string;tk:string;host_pk:string;name:string;directEndpoints?:string[]};
export type SessionRoute=PairLink|(Binding & {directEndpoint?:string})|LanDiscoveredPeer;
export type ActiveRoute={mode:'direct'|'relay';url:string};

export function hasRelay(binding:Binding){
  return Boolean(binding.tk && /^wss:\/\//i.test(binding.url));
}

export function directAddresses(binding:Binding){
  const addresses=[...(binding.directEndpoints??[])];
  if(!hasRelay(binding) && binding.url)addresses.push(binding.url);
  return addresses;
}
