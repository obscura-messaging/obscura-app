import { readFileSync } from 'fs';
import { resolve } from 'path';
import ts from 'typescript';

const source = (path: string) => readFileSync(resolve(__dirname, '../../..', path), 'utf8');
const sorted = (names: Iterable<string>) => [...names].sort();
const contract = ts.createSourceFile(
  'ObscuraModule.ts',
  source('src/native/ObscuraModule.ts'),
  ts.ScriptTarget.Latest,
);

/** The members of the string union `name` declared in `path`. */
function unionMembers(path: string, name: string): string[] {
  const declaration = ts
    .createSourceFile(path, source(path), ts.ScriptTarget.Latest)
    .statements.filter(ts.isTypeAliasDeclaration)
    .find(alias => alias.name.text === name);
  if (!declaration || !ts.isUnionTypeNode(declaration.type)) {
    throw new Error(`Expected a string union ${name} in ${path}`);
  }
  return declaration.type.types.map(type => {
    if (!ts.isLiteralTypeNode(type) || !ts.isStringLiteral(type.literal)) {
      throw new Error(`Expected only strings in ${name}`);
    }
    return type.literal.text;
  });
}

const methods = contract.statements
  .filter(ts.isInterfaceDeclaration)
  .find(declaration => declaration.name.text === 'ObscuraBridge')!
  .members.filter(ts.isMethodSignature)
  .map(method => method.name.getText(contract));

const android = source('android/app/src/main/java/dev/barrelmaker/obscura/ObscuraBridgeModule.kt');
const swift = source('ios/Obscura/ObscuraBridge.swift');
const objc = source('ios/Obscura/ObscuraBridge.m');

describe('native exports match the bridge contract', () => {
  it('exports exactly the TypeScript methods on Android', () => {
    const exported = [...android.matchAll(/@ReactMethod\s+fun\s+(\w+)/g)]
      .map(match => match[1])
      .filter(name => name !== 'addListener' && name !== 'removeListeners');
    expect(sorted(exported)).toEqual(sorted(methods));
  });

  it('exports every Swift selector through Objective-C, with no obsolete methods', () => {
    const declared = [...objc.matchAll(/RCT_EXTERN_METHOD\((\w+)/g)].map(match => match[1]);
    const implemented = [...swift.matchAll(/@objc\((\w+):/g)].map(match => match[1]);
    expect(sorted(declared)).toEqual(sorted(methods));
    expect(sorted(implemented)).toEqual(sorted(methods));
  });

  it('preserves the same deliberate error codes from the Rust core', () => {
    const codes = unionMembers('src/domain/errors.ts', 'ObscuraErrorCode');
    const rustErrors = source('core/src/error.rs');
    expect(sorted([...rustErrors.matchAll(/"([A-Z_]+)"/g)].map(match => match[1]))).toEqual(
      sorted(codes),
    );
  });

  it.each([
    ['AuthState', 'src/native/ObscuraModule.ts'],
    ['ConnectionState', 'src/native/ObscuraModule.ts'],
    ['ContentKind', 'src/native/ObscuraModule.ts'],
    ['DeliveryStatus', 'src/domain/chats.ts'],
    ['FriendStatus', 'src/domain/friends.ts'],
    ['IdentityVerification', 'src/domain/friends.ts'],
    ['LoginScenario', 'src/native/ObscuraModule.ts'],
    ['MediaType', 'src/domain/media.ts'],
  ])('names each %s as the Rust core does', (name, path) => {
    const names = source('core/src/js_names.rs').match(new RegExp(`^    ${name} {([^}]*)}`, 'm'));
    expect(sorted([...names![1].matchAll(/"(\w+)"/g)].map(match => match[1]))).toEqual(
      sorted(unionMembers(path, name)),
    );
  });
});
