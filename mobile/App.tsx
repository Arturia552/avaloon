import {ErrorBoundary,mount,Text,View} from 'nsh';
import * as mobileNative from 'avaloon-mobile-native';
import {DiffIndex,FederationSnapshotStore,SkillCatalog,SnapshotEngine,TerminalClientEngine,TerminalKeyEncoder,TextEngine} from 'avaloon-mobile-native';
import {
  registerNativeEngines,
  type NativeCanvasEngine,
  type NativeCanvasStageEngineConstructor,
  type NativePetSimulationEngineConstructor
} from '../shared/nativeEngines';
import {Action,captionClass,headingClass,restoreAppFontScale,space} from '../shared/ui';
import {MobileShell} from './MobileShell';
import {createTextShares} from './TextShares';

const petMobileNative=mobileNative as typeof mobileNative & {
  PetSimulationEngine?:NativePetSimulationEngineConstructor;
};
const canvasMobileNative=mobileNative as unknown as {
  CanvasEngine?:NativeCanvasEngine;
  CanvasStageEngine?:NativeCanvasStageEngineConstructor;
};
registerNativeEngines({
  CanvasEngine:canvasMobileNative.CanvasEngine,
  CanvasStageEngine:canvasMobileNative.CanvasStageEngine,
  DiffIndex,
  FederationSnapshotStore,
  SkillCatalog,
  SnapshotEngine,
  TerminalClientEngine,
  TerminalKeyEncoder,
  TextEngine,
  PetSimulationEngine:petMobileNative.PetSimulationEngine
});

mount(()=>{
  void restoreAppFontScale();
  const shares=createTextShares();
  return <ErrorBoundary fallback={(err,reset)=><View testID="mobile-error-boundary" class="flex-1 items-center justify-center gap-3 bg-background"
    style={{
      paddingTop:`calc(env(safe-area-inset-top) + ${space.xxl}px)`,
      paddingBottom:`calc(env(safe-area-inset-bottom) + ${space.xxl}px)`,
      paddingLeft:`calc(env(safe-area-inset-left) + ${space.xxl}px)`,
      paddingRight:`calc(env(safe-area-inset-right) + ${space.xxl}px)`
    }}>
    <Text role="header" accessibilityLevel={1} class={headingClass}>界面出错</Text>
    <Text class={`${captionClass} text-center`}>本地数据已保存，请重新加载界面。</Text>
    <Text class={`${captionClass} text-center`} style={{maxWidth:360}}>{err instanceof Error && err.message?err.message:String(err)}</Text>
    <Action size="lg" touch centered variant="primary" label="重新加载" onPress={reset}/>
  </View>}>
    <MobileShell shares={shares}/>
  </ErrorBoundary>;
});
