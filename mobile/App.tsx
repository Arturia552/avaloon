import {ErrorBoundary,mount,Text,View} from 'nsh';
import * as mobileNative from 'avaloon-mobile-native';
import {DiffIndex,FederationSnapshotStore,SkillCatalog,SnapshotEngine,TerminalClientEngine,TerminalKeyEncoder,TextEngine} from 'avaloon-mobile-native';
import {
  registerNativeEngines,
  type NativeCanvasEngine,
  type NativeCanvasStageEngineConstructor
} from '../shared/nativeEngines';
import {Action,AppScroll,captionClass,headingClass,layoutSpace,mobileMinimalCardSurface,restoreAppFontScale,space,typeClass} from '../shared/ui';
import {MobileShell} from './MobileShell';
import {createTextShares} from './TextShares';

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
  TextEngine
});

mount(()=>{
  void restoreAppFontScale();
  const shares=createTextShares();
  return <ErrorBoundary fallback={(err,reset)=><View testID="mobile-error-boundary" class="flex-1 bg-background" style={{minHeight:0}}>
    <AppScroll class="flex-1" style={{minHeight:0}}
      contentClass={`items-center justify-center ${layoutSpace.cardGap}`}
      contentStyle={{
        flexGrow:1,
        paddingTop:`calc(env(safe-area-inset-top) + ${space.xxl}px)`,
        paddingBottom:`calc(env(safe-area-inset-bottom) + ${space.xxl}px)`,
        paddingLeft:`calc(env(safe-area-inset-left) + ${space.xxl}px)`,
        paddingRight:`calc(env(safe-area-inset-right) + ${space.xxl}px)`
      }}>
      <Text role="header" accessibilityLevel={1} class={headingClass}>界面出错</Text>
      <Text class={`${captionClass} text-center`}>本地数据已保存，请重新加载界面。</Text>
      <View class={`w-full ${layoutSpace.rowPad}`} style={{maxWidth:360,...mobileMinimalCardSurface({tone:'danger',radius:16})}}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`} style={{minWidth:0}}>
          {err instanceof Error && err.message?err.message:String(err)}
        </Text>
      </View>
      <Action size="lg" touch centered variant="primary" label="重新加载" onPress={reset}/>
    </AppScroll>
  </View>}>
    <MobileShell shares={shares}/>
  </ErrorBoundary>;
});
