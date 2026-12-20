import {appInfo} from 'nsh';

function readRelease():string{
  try{
    return appInfo().version || '0.2.18';
  }catch{
    return '0.2.18';
  }
}

export const release:string=readRelease();
