import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import type { NavigatorScreenParams } from '@react-navigation/native';
import type { MediaType } from '../domain/viewer';
import type { Capture } from '../state/media';

export type MainTabParamList = {
  Camera: undefined;
  Chats: undefined;
};

/** Normalized navigation target for `MediaViewer`: either live stories starting at a user, or specific view-once pix IDs. */
export type MediaViewerParams =
  | { readonly mode: 'stories'; readonly initialUserId: string }
  | {
      readonly mode: 'pix';
      readonly userId: string;
      readonly username: string;
      readonly entryIds: readonly string[];
    };

export type RootStackParamList = {
  /** Shown while the cold-start auth check runs. */
  Splash: undefined;
  Auth: undefined;
  MainTabs: NavigatorScreenParams<MainTabParamList> | undefined;
  Chat: { userId: string; username: string };
  Friend: { userId: string; username: string };
  SafetyNumber: { userId: string; username: string };
  MediaPreview: { path: string; mediaType: MediaType };
  RecipientPicker: Capture;
  MediaViewer: MediaViewerParams;
  Profile: undefined;
  AddFriend: undefined;
  ScanFriend: undefined;
  Devices: undefined;
  ScanLink: undefined;
};

export type RootStackScreenProps<T extends keyof RootStackParamList> = NativeStackScreenProps<
  RootStackParamList,
  T
>;
